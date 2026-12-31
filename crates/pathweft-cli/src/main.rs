use pathweft_node::{
    self as node, DiscoveryLinkKind, ReplyTarget, Request, Response, storage, wire,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use pathweft_core::{
    AppChannel, ContactCard, Identity, NodeId, Payload, PublicKey, verification_code,
};
use serde_json::{Value, json};
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::net::UnixStream;
use uuid::Uuid;

mod apps;
mod feed;
mod groups;
mod mailbox;
mod qr;

#[derive(Parser)]
#[command(
    name = "pathweft",
    version,
    about = "Experimental desktop relay prototype"
)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create or inspect an identity. Private keys are never printed.
    Identity {
        #[command(subcommand)]
        command: IdentityCommand,
    },
    /// Share, check and block contact keys: QR contact cards, verification codes and blocking.
    Contact {
        #[command(subcommand)]
        command: ContactCommand,
    },
    /// Announcement feeds on local files: create, follow, publish and read signed posts.
    Feed {
        #[command(subcommand)]
        command: feed::FeedCommand,
    },
    /// Manage local group membership.
    Group {
        #[arg(long)]
        socket: PathBuf,
        #[command(subcommand)]
        command: groups::GroupCommand,
    },
    /// Run a node with explicitly configured contacts and routes.
    ///
    /// Protected Links are always used. `forward_secrecy` (experimental, until an outside
    /// review) is on unless the config sets it to `false`.
    Node {
        #[arg(long)]
        config: PathBuf,
        /// Enable the experimental restricted local app socket.
        #[arg(long)]
        app_access: bool,
    },
    /// Request access or use an approved desktop app pass.
    App {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        pass_file: PathBuf,
        #[command(subcommand)]
        command: apps::AppCommand,
    },
    /// Review and manage app requests through the owner socket.
    Apps {
        #[arg(long)]
        socket: PathBuf,
        #[command(subcommand)]
        command: apps::OwnerCommand,
    },
    /// Send text and wait for an authenticated receipt from the recipient. A personal
    /// text over 512 bytes goes as several messages, in order; if one part fails, the
    /// error names the parts that were delivered.
    Send {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        to: NodeId,
        /// The text, or `-` to read it from standard input (keeps it out of the process list).
        #[arg(long)]
        message: String,
        /// Deliver to this encrypted app channel.
        #[arg(long)]
        channel: Option<AppChannel>,
        /// Reply to the message with this id. Only the id travels; the other phone shows
        /// the original from its own copies, and only if its app is new enough.
        #[arg(long)]
        reply_to: Option<Uuid>,
        /// The original was your own text.
        #[arg(long)]
        reply_mine: bool,
        #[arg(long, default_value_t = 3000)]
        timeout_ms: u64,
    },
    /// Save encrypted text for delivery when its next-hop connection is available. A
    /// personal text over 512 bytes is saved as several messages, in order.
    Queue {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        to: NodeId,
        /// The text, or `-` to read it from standard input (keeps it out of the process list).
        #[arg(long)]
        message: String,
        /// Deliver to this encrypted app channel.
        #[arg(long)]
        channel: Option<AppChannel>,
        /// Reply to the message with this id. Only the id travels; the other phone shows
        /// the original from its own copies, and only if its app is new enough.
        #[arg(long)]
        reply_to: Option<Uuid>,
        /// The original was your own text.
        #[arg(long)]
        reply_mine: bool,
        /// How long the message may wait, in seconds: 1 to 604800 (7 days). The default is 86400
        /// (24 hours).
        #[arg(long, default_value_t = 86400, value_parser = clap::value_parser!(u64).range(1..=604800))]
        ttl_seconds: u64,
    },
    /// Set up or use an offline mailbox and single-use invites.
    Mailbox {
        #[command(subcommand)]
        command: mailbox::MailboxCommand,
    },
    /// Inspect delivery history, cancel unsent text, or forget terminal records.
    Outbox {
        #[arg(long)]
        socket: PathBuf,
        #[command(subcommand)]
        command: OutboxCommand,
    },
    /// List, read or forget encrypted incoming messages retained on this node.
    Inbox {
        #[arg(long)]
        socket: PathBuf,
        /// Operate on this app channel's messages.
        #[arg(long)]
        channel: Option<AppChannel>,
        #[command(subcommand)]
        command: InboxCommand,
    },
    /// Inspect forward-secrecy sessions and manage strict restart approval (counts and ids only;
    /// never a secret).
    ///
    /// Forward secrecy is on by default (the config's `forward_secrecy` switch) and still
    /// EXPERIMENTAL: it has had no outside review. Set `"forward_secrecy": false` to turn it off.
    Sessions {
        #[arg(long)]
        socket: PathBuf,
        #[command(subcommand)]
        command: SessionsCommand,
    },
    /// Inspect a running node's public status/counters.
    Status {
        #[arg(long)]
        socket: PathBuf,
    },
    /// The Nearby public channel of a running node (needs `"nearby": true` in its config).
    Nearby {
        #[command(subcommand)]
        command: NearbyCommand,
    },
    /// Report a live discovery link up or down (the node needs discovery enabled).
    Link {
        #[command(subcommand)]
        command: LinkCommand,
    },
    /// Find neighbours on one local network by themselves (E-18; needs discovery and Protected
    /// Links, and a node that listens on that network, for example on 0.0.0.0).
    Lan {
        #[command(subcommand)]
        command: LanCommand,
    },
    /// Add or replace a manually configured route.
    Route {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        to: NodeId,
        #[arg(long)]
        via: SocketAddr,
    },
    // delivery check (D-94): create the owner's delivery-check key file (mode 0600, never
    // overwritten) and print only the public key.
    #[command(name = "check-keygen")]
    CheckKeygen {
        #[arg(long)]
        key: PathBuf,
    },
    // delivery check (D-94): open sealed delivery-check reports, one JSON per line.
    #[command(name = "check-open")]
    CheckOpen {
        #[arg(long)]
        key: PathBuf,
        files: Vec<PathBuf>,
    },
}

#[derive(Subcommand)]
enum NearbyCommand {
    /// Show the Nearby status of the node.
    Status {
        #[arg(long)]
        socket: PathBuf,
    },
    /// Read Nearby messages, oldest first.
    Read {
        #[arg(long)]
        socket: PathBuf,
        /// Only messages after this seq.
        #[arg(long)]
        after: Option<u64>,
        /// At most this many messages (1 to 200).
        #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u64).range(1..=200))]
        limit: u64,
    },
    /// Write one Nearby message. Your name here is set in the app; this command only sends.
    Send {
        #[arg(long)]
        socket: PathBuf,
        /// The text, or `-` to read it from standard input (keeps it out of the process list).
        #[arg(long)]
        text: String,
    },
}

#[derive(Subcommand)]
enum LinkCommand {
    /// Tell the node a neighbour address is reachable.
    Up {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        address: SocketAddr,
        #[arg(long, value_parser = parse_link_kind)]
        kind: DiscoveryLinkKind,
    },
    /// Tell the node a neighbour address is gone.
    Down {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        address: SocketAddr,
    },
}

#[derive(Subcommand)]
enum LanCommand {
    /// Announce this node on the network and list the Pathweft nodes heard there as links. Name a
    /// Wi-Fi or Ethernet network only, never mobile data or a VPN.
    On {
        #[arg(long)]
        socket: PathBuf,
        /// This computer's IPv4 address on the network with its prefix, e.g. 192.168.1.20/24.
        #[arg(long)]
        interface: String,
        /// The announcement port, the same on every device.
        #[arg(long)]
        port: Option<u16>,
    },
    /// Stop announcing and drop the links found on the network.
    Off {
        #[arg(long)]
        socket: PathBuf,
    },
}

fn parse_link_kind(text: &str) -> Result<DiscoveryLinkKind, String> {
    match text {
        "lan" => Ok(DiscoveryLinkKind::Lan),
        "direct_wifi" => Ok(DiscoveryLinkKind::DirectWifi),
        "ble" => Ok(DiscoveryLinkKind::Ble),
        "other" => Ok(DiscoveryLinkKind::Other),
        _ => Err("kind must be lan, direct_wifi, ble or other".into()),
    }
}

#[derive(Subcommand)]
enum SessionsCommand {
    /// List each contact's hello keys, sessions, strict flag and any pending restart request.
    List,
    /// Turn strict restart approval on or off for a pinned contact. Turning it off clears any
    /// pending restart request for that contact.
    Strict {
        #[arg(long)]
        contact: NodeId,
        #[arg(long, conflicts_with = "off", required_unless_present = "off")]
        on: bool,
        #[arg(long)]
        off: bool,
    },
    /// Approve a contact's pending restart request. `--received-ms` is the request's
    /// `received_ms` from `sessions list`, so a newer request is never approved by mistake.
    Approve {
        #[arg(long)]
        contact: NodeId,
        #[arg(long)]
        received_ms: u64,
        /// Name the exact group for a group-only session.
        #[arg(long)]
        group: Option<NodeId>,
    },
    /// Reject a contact's pending restart request silently (no reset is sent).
    Reject {
        #[arg(long)]
        contact: NodeId,
        #[arg(long)]
        received_ms: u64,
        /// Name the exact group for a group-only session.
        #[arg(long)]
        group: Option<NodeId>,
    },
}

#[derive(Subcommand)]
enum OutboxCommand {
    List,
    Cancel {
        #[arg(long)]
        message_id: String,
    },
    Forget {
        #[arg(long)]
        message_id: String,
    },
}

#[derive(Subcommand)]
enum InboxCommand {
    List,
    Read {
        #[arg(long)]
        message_id: String,
        /// The sender's node ID; needed only when two senders used this message ID.
        #[arg(long)]
        source: Option<NodeId>,
    },
    Forget {
        #[arg(long)]
        message_id: String,
        /// The sender's node ID; needed only when two senders used this message ID.
        #[arg(long)]
        source: Option<NodeId>,
    },
    /// Delete every message of the app named by --channel (for an uninstalled app).
    ForgetApp,
}

#[derive(Subcommand)]
enum ContactCommand {
    /// Print your contact card as text and as a terminal QR code for someone to scan.
    Card {
        #[arg(long)]
        identity: PathBuf,
        /// Optional label shown to the other person (1-32 ASCII letters, digits, '_' or '-').
        #[arg(long)]
        name: Option<String>,
        /// Print only the card text.
        #[arg(long)]
        no_qr: bool,
    },
    /// Check someone's card and print the public key to pin as a contact.
    Parse { card: String },
    /// Pin someone's key on a running node (in memory, like `route`; also add it to the config file to keep it).
    Add {
        #[arg(long)]
        socket: PathBuf,
        /// Their contact card or 128-hex public key.
        #[arg(long)]
        peer: String,
    },
    /// Print the code to compare with the other person, in person or by voice (never over Pathweft).
    Code {
        #[arg(long)]
        identity: PathBuf,
        /// Their contact card or 128-hex public key.
        #[arg(long)]
        peer: String,
    },
    /// Block a contact: drop their incoming messages with no receipt (survives restart).
    Block {
        #[arg(long)]
        socket: PathBuf,
        /// Their 64-hex node ID, 128-hex public key, or contact card.
        #[arg(long)]
        contact: String,
    },
    /// Remove a contact from the block list.
    Unblock {
        #[arg(long)]
        socket: PathBuf,
        /// Their 64-hex node ID, 128-hex public key, or contact card.
        #[arg(long)]
        contact: String,
    },
    /// List blocked contact node IDs.
    Blocks {
        #[arg(long)]
        socket: PathBuf,
    },
}

/// Most bytes read from standard input for a `-` value.
const MAX_STDIN_VALUE_BYTES: u64 = 64 * 1024;

/// A value given on the command line, or `-` to read it from `input` (standard input) instead, so
/// message text and invite cards need not appear in the process list or shell history (CLI review
/// C-1, S-16). One trailing newline is dropped.
pub(crate) fn value_or_input(value: String, input: impl std::io::Read) -> Result<String> {
    use std::io::Read as _;
    if value != "-" {
        return Ok(value);
    }
    let mut text = String::new();
    input
        .take(MAX_STDIN_VALUE_BYTES + 1)
        .read_to_string(&mut text)
        .context("read the value from standard input")?;
    anyhow::ensure!(
        text.len() as u64 <= MAX_STDIN_VALUE_BYTES,
        "standard input exceeds {MAX_STDIN_VALUE_BYTES} bytes"
    );
    if let Some(stripped) = text.strip_suffix('\n') {
        text.truncate(stripped.strip_suffix('\r').unwrap_or(stripped).len());
    }
    Ok(text)
}

/// `value_or_input` with the process's standard input.
pub(crate) fn reply_target(to: Option<Uuid>, mine: bool) -> Result<Option<ReplyTarget>> {
    match (to, mine) {
        (Some(to), mine) => Ok(Some(ReplyTarget { to, mine })),
        (None, true) => bail!("--reply-mine needs --reply-to"),
        (None, false) => Ok(None),
    }
}

fn value_or_stdin(value: String) -> Result<String> {
    value_or_input(value, std::io::stdin().lock())
}

fn peer_key(peer: &str) -> Result<PublicKey> {
    if peer.starts_with("pathweft:") {
        Ok(ContactCard::parse(peer)?.key)
    } else {
        Ok(peer.parse()?)
    }
}

fn peer_id(peer: &str) -> Result<NodeId> {
    if peer.starts_with("pathweft:") {
        Ok(ContactCard::parse(peer)?.key.node_id())
    } else if peer.len() == 128 {
        Ok(peer.parse::<PublicKey>()?.node_id())
    } else {
        Ok(peer.parse::<NodeId>()?)
    }
}

#[derive(Subcommand)]
enum IdentityCommand {
    New {
        #[arg(long)]
        out: PathBuf,
    },
    Show {
        #[arg(long)]
        identity: PathBuf,
    },
    /// Move an old single-key identity and every file bound to it into a new
    /// `old-identity-<date>` folder inside the state directory. Nothing is deleted.
    ArchiveOld {
        #[arg(long)]
        dir: PathBuf,
    },
}

fn public_identity(identity: &Identity) -> Value {
    json!({"id":identity.id(), "public_key":identity.public_key()})
}

pub(crate) async fn exchange(
    socket: &Path,
    request: &impl serde::Serialize,
    wait: Duration,
) -> Result<Value> {
    storage::check_node_socket(socket)?;
    let reply: Response = tokio::time::timeout(wait, async {
        let mut stream = UnixStream::connect(socket)
            .await
            .context("connect to local node")?;
        wire::write(&mut stream, request).await?;
        wire::read(&mut stream).await
    })
    .await
    .context("local node request timed out")??;
    if !reply.ok {
        bail!(
            "{}",
            reply
                .error
                .unwrap_or_else(|| "node rejected request".into())
        );
    }
    reply.result.context("missing result from node")
}

#[tokio::main]
async fn main() -> Result<()> {
    match Args::parse().command {
        Command::Identity { command } => {
            let identity = match command {
                IdentityCommand::New { out } => {
                    let identity = Identity::generate()?;
                    storage::save_identity(&out, &identity)?;
                    identity
                }
                IdentityCommand::Show { identity } => storage::load_identity(&identity)?,
                IdentityCommand::ArchiveOld { dir } => {
                    let archive = storage::archive_old_identity(&dir)?;
                    println!("{}", json!({"archived_to": archive}));
                    return Ok(());
                }
            };
            println!("{}", public_identity(&identity));
        }
        Command::Contact { command } => match command {
            ContactCommand::Card {
                identity,
                name,
                no_qr,
            } => {
                let identity = storage::load_identity(&identity)?;
                let card = ContactCard::new(identity.public_key(), name)?.to_string();
                if !no_qr {
                    print!("{}", qr::render(&card)?);
                }
                println!("{card}");
            }
            ContactCommand::Parse { card } => {
                let card = ContactCard::parse(&card)?;
                println!(
                    "{}",
                    json!({"id":card.key.node_id(), "public_key":card.key, "name":card.name,
                        "note":"Add public_key to your node's contacts. They must also add yours, or replies are dropped."})
                );
            }
            ContactCommand::Add { socket, peer } => {
                let request = Request::AddContact {
                    public_key: peer_key(&peer)?,
                };
                println!(
                    "{}",
                    exchange(&socket, &request, Duration::from_secs(5)).await?
                );
            }
            ContactCommand::Code { identity, peer } => {
                let identity = storage::load_identity(&identity)?;
                println!(
                    "{}",
                    verification_code(&identity.public_key(), &peer_key(&peer)?)?
                );
            }
            ContactCommand::Block { socket, contact } => {
                let request = Request::ContactBlock {
                    contact: peer_id(&contact)?,
                };
                println!(
                    "{}",
                    exchange(&socket, &request, Duration::from_secs(5)).await?
                );
            }
            ContactCommand::Unblock { socket, contact } => {
                let request = Request::ContactUnblock {
                    contact: peer_id(&contact)?,
                };
                println!(
                    "{}",
                    exchange(&socket, &request, Duration::from_secs(5)).await?
                );
            }
            ContactCommand::Blocks { socket } => {
                println!(
                    "{}",
                    exchange(&socket, &Request::ContactBlocks, Duration::from_secs(5)).await?
                );
            }
        },
        Command::Feed { command } => feed::run(command).await?,
        Command::Group { socket, command } => groups::run(&socket, command).await?,
        Command::Node { config, app_access } => {
            node::run_with_app_access(&config, app_access).await?
        }
        Command::App {
            socket,
            pass_file,
            command,
        } => apps::run(&socket, &pass_file, command).await?,
        Command::Apps { socket, command } => apps::manage(&socket, command).await?,
        Command::Queue {
            socket,
            to,
            message,
            channel,
            reply_to,
            reply_mine,
            ttl_seconds,
        } => {
            let message = value_or_stdin(message)?;
            let reply = exchange(
                &socket,
                &Request::Queue {
                    to,
                    message,
                    channel,
                    reply: reply_target(reply_to, reply_mine)?,
                    ttl_ms: ttl_seconds * 1000,
                },
                Duration::from_secs(3),
            )
            .await?;
            println!("{reply}");
        }
        Command::Mailbox { command } => {
            mailbox::run(command).await?;
        }
        Command::Sessions { socket, command } => {
            let request = match command {
                SessionsCommand::List => Request::Sessions,
                SessionsCommand::Strict { contact, on, .. } => Request::SetStrictRestart {
                    contact,
                    strict: on,
                },
                SessionsCommand::Approve {
                    contact,
                    received_ms,
                    group: Some(group),
                } => Request::GroupRestartDecision {
                    group,
                    peer: contact,
                    received_ms,
                    approve: true,
                },
                SessionsCommand::Approve {
                    contact,
                    received_ms,
                    group: None,
                } => Request::ApproveRestart {
                    contact,
                    received_ms,
                },
                SessionsCommand::Reject {
                    contact,
                    received_ms,
                    group: Some(group),
                } => Request::GroupRestartDecision {
                    group,
                    peer: contact,
                    received_ms,
                    approve: false,
                },
                SessionsCommand::Reject {
                    contact,
                    received_ms,
                    group: None,
                } => Request::RejectRestart {
                    contact,
                    received_ms,
                },
            };
            // A decision about a member of a group is a group request (D-61).
            let answer = if matches!(request, Request::GroupRestartDecision { .. }) {
                groups::ask(&socket, &request, groups::GROUP_WAIT).await?
            } else {
                exchange(&socket, &request, Duration::from_secs(3)).await?
            };
            println!("{answer}");
        }
        Command::Outbox { socket, command } => {
            let request = match command {
                OutboxCommand::List => Request::Outbox,
                OutboxCommand::Cancel { message_id } => Request::Cancel {
                    message_id: message_id.parse().context("invalid message UUID")?,
                },
                OutboxCommand::Forget { message_id } => Request::Forget {
                    message_id: message_id.parse().context("invalid message UUID")?,
                },
            };
            println!(
                "{}",
                exchange(&socket, &request, Duration::from_secs(3)).await?
            );
        }
        Command::Inbox {
            socket,
            channel,
            command,
        } => {
            let request = match command {
                InboxCommand::List => Request::Inbox { channel },
                InboxCommand::Read { message_id, source } => Request::InboxRead {
                    message_id: message_id.parse().context("invalid message UUID")?,
                    source,
                    channel,
                },
                InboxCommand::Forget { message_id, source } => Request::InboxForget {
                    message_id: message_id.parse().context("invalid message UUID")?,
                    source,
                    channel,
                },
                InboxCommand::ForgetApp => Request::InboxForgetApp {
                    channel: channel.context("forget-app needs --channel")?,
                },
            };
            println!(
                "{}",
                exchange(&socket, &request, Duration::from_secs(3)).await?
            );
        }
        Command::Send {
            socket,
            to,
            message,
            channel,
            reply_to,
            reply_mine,
            timeout_ms,
        } => {
            let message = value_or_stdin(message)?;
            // A personal text may be longer: the node splits it into ordinary messages. An
            // app's text keeps the 512-byte limit.
            if channel.is_none() {
                anyhow::ensure!(
                    !message.is_empty() && message.len() <= 4000,
                    "message must contain 1 to 4000 UTF-8 bytes"
                );
            } else {
                Payload::text(
                    message.clone(),
                    channel.clone(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0),
                )
                .validate()?;
            }
            anyhow::ensure!(
                (100..=10_000).contains(&timeout_ms),
                "timeout-ms must be 100..10000"
            );
            let reply = exchange(
                &socket,
                &Request::Send {
                    to,
                    message,
                    channel,
                    reply: reply_target(reply_to, reply_mine)?,
                    timeout_ms,
                },
                Duration::from_millis(timeout_ms + 3000),
            )
            .await?;
            println!("{reply}");
        }
        Command::Status { socket } => {
            println!(
                "{}",
                exchange(&socket, &Request::Status, Duration::from_secs(3)).await?
            );
        }
        Command::Nearby { command } => {
            let (socket, request) = match command {
                NearbyCommand::Status { socket } => (socket, Request::NearbyStatus),
                NearbyCommand::Read {
                    socket,
                    after,
                    limit,
                } => (
                    socket,
                    Request::NearbyRead {
                        after,
                        limit: Some(limit),
                    },
                ),
                NearbyCommand::Send { socket, text } => {
                    let text = value_or_stdin(text)?;
                    (socket, Request::NearbySend { text })
                }
            };
            println!(
                "{}",
                exchange(&socket, &request, Duration::from_secs(10)).await?
            );
        }
        Command::Link { command } => {
            let (socket, request) = match command {
                LinkCommand::Up {
                    socket,
                    address,
                    kind,
                } => (
                    socket,
                    Request::LinkUp {
                        address,
                        kind,
                        expected_peer: None,
                    },
                ),
                LinkCommand::Down { socket, address } => (socket, Request::LinkDown { address }),
            };
            println!(
                "{}",
                exchange(&socket, &request, Duration::from_secs(3)).await?
            );
        }
        Command::Lan { command } => {
            let (socket, request) = match command {
                LanCommand::On {
                    socket,
                    interface,
                    port,
                } => (
                    socket,
                    Request::Lan {
                        interface: Some(interface),
                        port,
                    },
                ),
                LanCommand::Off { socket } => (
                    socket,
                    Request::Lan {
                        interface: None,
                        port: None,
                    },
                ),
            };
            println!(
                "{}",
                exchange(&socket, &request, Duration::from_secs(3)).await?
            );
        }
        Command::Route { socket, to, via } => {
            println!(
                "{}",
                exchange(
                    &socket,
                    &Request::Route {
                        to,
                        via,
                        expected_peer: None
                    },
                    Duration::from_secs(3)
                )
                .await?
            );
        }
        // delivery check (D-94)
        Command::CheckKeygen { key } => {
            println!("{}", node::check_keygen(&key)?);
        }
        // delivery check (D-94): print every report that opens, then fail if any did not.
        Command::CheckOpen { key, files } => {
            let mut failed = false;
            for file in &files {
                match node::check_open_report(&key, file) {
                    Ok(opened) => println!("{opened}"),
                    Err(error) => {
                        failed = true;
                        eprintln!("{}: {error:#}", file.display());
                    }
                }
            }
            if failed {
                bail!("some sealed reports could not be opened");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tokio::{io::AsyncReadExt, net::UnixListener};

    /// S-17 regression (CLI review C-2). A real node's control socket always sits in a private
    /// (0700) folder it owns, because the node refuses to start otherwise. Before the fix the CLI
    /// sent its request (message text, invite cards) to any socket at the given path, so a socket
    /// another user planted in a shared folder received it (this test failed). Now it refuses.
    /// S-16: `-` reads the value from standard input, without its final newline, and is capped.
    #[test]
    fn queue_waits_24_hours_by_default_and_accepts_up_to_7_days() {
        let id = "ab".repeat(32);
        let parse = |extra: &[&str]| {
            let mut args = vec![
                "pathweft",
                "queue",
                "--socket",
                "s",
                "--to",
                &id,
                "--message",
                "m",
            ];
            args.extend_from_slice(extra);
            Args::try_parse_from(args)
        };
        let ttl = |args: Args| match args.command {
            Command::Queue { ttl_seconds, .. } => ttl_seconds,
            _ => panic!("not a queue command"),
        };
        assert_eq!(ttl(parse(&[]).unwrap()), 86_400);
        assert_eq!(ttl(parse(&["--ttl-seconds", "604800"]).unwrap()), 604_800);
        assert_eq!(ttl(parse(&["--ttl-seconds", "1"]).unwrap()), 1);
        assert!(parse(&["--ttl-seconds", "604801"]).is_err());
        assert!(parse(&["--ttl-seconds", "0"]).is_err());
    }

    /// D-39: the owner sets the groups permission with its own command, and the app reads the
    /// status with `app group-status`. Neither takes a group, a contact or a channel.
    #[test]
    fn the_groups_permission_and_the_app_group_status_parse() {
        let id = "11111111-2222-4333-8444-555555555555";
        let owner = |setting: &str| {
            Args::try_parse_from([
                "pathweft",
                "apps",
                "--socket",
                "s",
                "groups",
                "--request-id",
                id,
                setting,
            ])
        };
        let setting = |args: Args| match args.command {
            Command::Apps {
                command:
                    apps::OwnerCommand::Groups {
                        request_id,
                        setting,
                    },
                ..
            } => (
                request_id.to_string(),
                matches!(setting, apps::GroupsSetting::On),
            ),
            _ => panic!("not the groups command"),
        };
        assert_eq!(setting(owner("on").unwrap()), (id.to_owned(), true));
        assert_eq!(setting(owner("off").unwrap()), (id.to_owned(), false));
        assert!(owner("maybe").is_err());
        assert!(
            Args::try_parse_from(["pathweft", "apps", "--socket", "s", "groups", "on"]).is_err()
        );
        let status = Args::try_parse_from([
            "pathweft",
            "app",
            "--socket",
            "s",
            "--pass-file",
            "p",
            "group-status",
        ])
        .unwrap();
        assert!(matches!(
            status.command,
            Command::App {
                command: apps::AppCommand::GroupStatus,
                ..
            }
        ));
        assert!(
            Args::try_parse_from([
                "pathweft",
                "app",
                "--socket",
                "s",
                "--pass-file",
                "p",
                "group-status",
                "--group",
                "x",
            ])
            .is_err()
        );
    }

    #[test]
    fn a_dash_value_is_read_from_standard_input() {
        let read = |value: &str, input: &str| value_or_input(value.into(), input.as_bytes());
        assert_eq!(read("hello", "ignored").unwrap(), "hello");
        assert_eq!(read("-", "secret card\n").unwrap(), "secret card");
        assert_eq!(read("-", "line one\r\n").unwrap(), "line one");
        assert_eq!(read("-", "two\nlines\n").unwrap(), "two\nlines");
        assert_eq!(read("-", "").unwrap(), "");
        let big = "x".repeat(MAX_STDIN_VALUE_BYTES as usize + 1);
        assert!(read("-", &big).is_err());
    }

    #[tokio::test]
    async fn the_cli_refuses_a_socket_in_a_shared_folder() {
        let dir = PathBuf::from(format!("/tmp/pw-cli-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let path = dir.join("node.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let planted = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut got = Vec::new();
            let _ = tokio::time::timeout(Duration::from_millis(500), stream.read_to_end(&mut got))
                .await;
            got
        });
        let secret = "pathweft:mailbox-invite/secret-would-leak";
        let result = exchange(
            &path,
            &Request::MailboxRedeem {
                card: secret.into(),
                labels: vec![],
                contact_labels: vec![],
                identity: None,
            },
            Duration::from_millis(300),
        )
        .await;
        let received = tokio::time::timeout(Duration::from_secs(2), planted)
            .await
            .map(|joined| joined.unwrap_or_default())
            .unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(result.is_err());
        assert!(
            !String::from_utf8_lossy(&received).contains(secret),
            "the invite card reached a socket in a world-writable folder"
        );
    }
}
