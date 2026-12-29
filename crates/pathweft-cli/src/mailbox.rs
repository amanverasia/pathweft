use crate::{exchange, qr, value_or_stdin};
use anyhow::{Result, ensure};
use clap::Subcommand;
use pathweft_core::{AppChannel, NodeId, PublicKey};
use pathweft_node::{
    DEFAULT_WAIT_MS, MAX_INVITE_LABELS, MAX_INVITE_TTL_MS, MAX_WAIT_MS, MIN_INVITE_TTL_MS,
    MailboxRelay, Request,
};
use serde_json::json;
use std::{net::SocketAddr, path::PathBuf, time::Duration};
use uuid::Uuid;

const LOCAL_TIMEOUT: Duration = Duration::from_secs(5);
const NETWORK_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Subcommand)]
pub(crate) enum MailboxCommand {
    /// Generate a private deposit label to share with one contact.
    NewLabel,
    /// Allow a label on a node configured to store sealed copies.
    Register {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        label: Uuid,
        #[arg(long)]
        public_key: PublicKey,
    },
    /// Queue text for a contact's pinned pickup relay.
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
        #[arg(long)]
        label: Uuid,
        #[arg(long)]
        relay_address: Option<SocketAddr>,
        #[arg(long)]
        relay_key: PublicKey,
        #[arg(long, default_value_t = DEFAULT_WAIT_MS / 1000,
            value_parser = clap::value_parser!(u64).range(1..=MAX_WAIT_MS / 1000))]
        ttl_seconds: u64,
    },
    /// Create, list, or revoke single-use mailbox invites on a relay node.
    Invite {
        #[command(subcommand)]
        command: InviteCommand,
    },
    /// List or revoke redeemed mailbox accounts on a relay node.
    Accounts {
        #[command(subcommand)]
        command: AccountsCommand,
    },
    /// Redeem a single-use mailbox invite card from this node.
    Redeem {
        #[arg(long)]
        socket: PathBuf,
        /// The invite card, or `-` to read it from standard input. It holds the invite secret:
        /// prefer `-` or `--card-file` so it stays out of the process list and shell history.
        #[arg(
            long,
            required_unless_present = "card_file",
            conflicts_with = "card_file"
        )]
        card: Option<String>,
        /// Read the invite card from this file.
        #[arg(long)]
        card_file: Option<PathBuf>,
        #[arg(long = "label")]
        labels: Vec<Uuid>,
        #[arg(long)]
        identity: Option<PathBuf>,
    },
    /// Add, remove, or reconcile pickup labels on this node's redeemed mailbox account.
    Label {
        #[command(subcommand)]
        command: LabelCommand,
    },
    /// Set, clear or list where this node leaves mail for a contact it cannot reach directly. The
    /// node then drops waiting messages at that mailbox by itself.
    Drop {
        #[command(subcommand)]
        command: DropCommand,
    },
    /// Leave this node's redeemed mailbox account. Pickup stops and the account and its default
    /// key are forgotten at once; its labels are removed at the relay if it answers within a few
    /// seconds. The relay keeps an empty account until its owner revokes it, contacts' old labels
    /// stop working, and joining a mailbox again needs a new invite.
    Leave {
        #[arg(long)]
        socket: PathBuf,
    },
}

#[derive(Subcommand)]
pub(crate) enum InviteCommand {
    /// Generate a single-use mailbox invite code and optional QR on stdout.
    New {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=i64::from(MAX_INVITE_LABELS)))]
        max_labels: Option<u8>,
        #[arg(
            long,
            conflicts_with = "no_expiry",
            value_parser = clap::value_parser!(u64)
                .range((MIN_INVITE_TTL_MS / 1000)..=(MAX_INVITE_TTL_MS / 1000))
        )]
        ttl_seconds: Option<u64>,
        #[arg(long)]
        no_expiry: bool,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..=MAX_WAIT_MS / 1000))]
        max_wait_seconds: Option<u64>,
        #[arg(long)]
        address: Option<SocketAddr>,
        #[arg(long)]
        note: Option<String>,
        /// Print only JSON (without the terminal QR block).
        #[arg(long)]
        no_qr: bool,
    },
    /// List active (unredeemed, unexpired) invites on the relay.
    List {
        #[arg(long)]
        socket: PathBuf,
    },
    /// Revoke one or all unused invites on the relay.
    Revoke {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long, conflicts_with = "all", required_unless_present = "all")]
        id: Option<String>,
        #[arg(long, required_unless_present = "id")]
        all: bool,
    },
}

#[derive(Subcommand)]
pub(crate) enum AccountsCommand {
    /// List active redeemed mailbox accounts on the relay.
    List {
        #[arg(long)]
        socket: PathBuf,
    },
    /// Revoke one mailbox account and purge all of its labels and stored copies.
    Revoke {
        #[arg(long)]
        socket: PathBuf,
        #[arg(
            long,
            conflicts_with = "invite_id",
            required_unless_present = "invite_id"
        )]
        public_key: Option<PublicKey>,
        #[arg(long, required_unless_present = "public_key")]
        invite_id: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum DropCommand {
    /// Set the mailbox a contact gave us: their relay and the deposit label for it.
    Set {
        #[arg(long)]
        socket: PathBuf,
        /// The contact (64-hex node ID), already pinned.
        #[arg(long)]
        contact: NodeId,
        #[arg(long)]
        label: Uuid,
        #[arg(long)]
        relay_address: Option<SocketAddr>,
        #[arg(long)]
        relay_key: PublicKey,
    },
    /// Pause automatic drop-off and remove the manual setting.
    Clear {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        contact: NodeId,
    },
    /// Use the contact’s latest verified mailbox update.
    Automatic {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        contact: NodeId,
    },
    /// Keep this pin manual-only after known update counter loss.
    ManualOnly {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        contact: NodeId,
    },
    /// Show the effective target and latest outbound update.
    Status {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        contact: NodeId,
    },
    /// Retry the latest unconfirmed outbound update.
    Retry {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        contact: NodeId,
    },
    /// List the mailbox set for each contact.
    List {
        #[arg(long)]
        socket: PathBuf,
    },
}

#[derive(Subcommand)]
pub(crate) enum LabelCommand {
    /// Register an additional pickup label on the active pinned mailbox account.
    Add {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        label: Option<Uuid>,
        /// The contact (64-hex node ID) this label is for. The node remembers it, and blocking the
        /// contact then removes the label. A blocked contact, or one that already has a label, is
        /// refused.
        #[arg(long)]
        contact: Option<NodeId>,
    },
    /// Remove a pickup label and its relay copies from the active pinned mailbox account.
    Remove {
        #[arg(long)]
        socket: PathBuf,
        #[arg(long)]
        label: Uuid,
    },
    /// Reconcile and list active pickup labels from the pinned mailbox relay.
    List {
        #[arg(long)]
        socket: PathBuf,
    },
    /// Show which label this node issued to which contact, and the labels waiting to be removed
    /// at the relay (a blocked contact's label is removed by the node, and retried until the
    /// relay answers).
    Contacts {
        #[arg(long)]
        socket: PathBuf,
    },
}

/// Most bytes read from an invite card file (cards are under 300 characters).
const MAX_CARD_FILE_BYTES: u64 = 4096;

/// The invite card from `--card` (or `-` for standard input) or from `--card-file`, trimmed.
fn read_card(card: Option<String>, card_file: Option<PathBuf>) -> Result<String> {
    use anyhow::Context as _;
    use std::io::Read as _;
    let text = match (card, card_file) {
        (Some(card), None) => value_or_stdin(card)?,
        (None, Some(path)) => {
            let mut text = String::new();
            std::fs::File::open(&path)
                .with_context(|| format!("open card file {}", path.display()))?
                .take(MAX_CARD_FILE_BYTES + 1)
                .read_to_string(&mut text)?;
            anyhow::ensure!(
                text.len() as u64 <= MAX_CARD_FILE_BYTES,
                "card file is too large"
            );
            text
        }
        _ => anyhow::bail!("give exactly one of --card or --card-file"),
    };
    Ok(text.trim().to_string())
}

pub(crate) async fn run(command: MailboxCommand) -> Result<()> {
    let (socket, request, wait, print_qr_card) = match command {
        MailboxCommand::NewLabel => {
            println!("{}", json!({"label": Uuid::new_v4()}));
            return Ok(());
        }
        MailboxCommand::Register {
            socket,
            label,
            public_key,
        } => (
            socket,
            Request::RegisterMailbox { label, public_key },
            LOCAL_TIMEOUT,
            false,
        ),
        MailboxCommand::Queue {
            socket,
            to,
            message,
            channel,
            label,
            relay_address,
            relay_key,
            ttl_seconds,
        } => (
            socket,
            Request::QueueMailbox {
                reply: None,
                to,
                message: value_or_stdin(message)?,
                channel,
                label,
                relay: MailboxRelay {
                    address: relay_address,
                    public_key: relay_key,
                },
                ttl_ms: ttl_seconds * 1000,
            },
            LOCAL_TIMEOUT,
            false,
        ),
        MailboxCommand::Invite { command } => match command {
            InviteCommand::New {
                socket,
                max_labels,
                ttl_seconds,
                no_expiry,
                max_wait_seconds,
                address,
                note,
                no_qr,
            } => (
                socket,
                Request::MailboxInviteNew {
                    max_labels,
                    ttl_ms: ttl_seconds.map(|s| s * 1000),
                    no_expiry,
                    max_wait_ms: max_wait_seconds.map(|s| s * 1000),
                    address,
                    note,
                },
                LOCAL_TIMEOUT,
                !no_qr,
            ),
            InviteCommand::List { socket } => {
                (socket, Request::MailboxInviteList, LOCAL_TIMEOUT, false)
            }
            InviteCommand::Revoke { socket, id, all } => (
                socket,
                Request::MailboxInviteRevoke { id, all },
                LOCAL_TIMEOUT,
                false,
            ),
        },
        MailboxCommand::Accounts { command } => match command {
            AccountsCommand::List { socket } => {
                (socket, Request::MailboxAccountsList, LOCAL_TIMEOUT, false)
            }
            AccountsCommand::Revoke {
                socket,
                public_key,
                invite_id,
            } => (
                socket,
                Request::MailboxAccountsRevoke {
                    public_key,
                    invite_id,
                },
                LOCAL_TIMEOUT,
                false,
            ),
        },
        MailboxCommand::Redeem {
            socket,
            card,
            card_file,
            labels,
            identity,
        } => (
            socket,
            Request::MailboxRedeem {
                card: read_card(card, card_file)?,
                labels,
                contact_labels: Vec::new(),
                identity,
            },
            NETWORK_TIMEOUT,
            false,
        ),
        MailboxCommand::Leave { socket } => (socket, Request::MailboxLeave, NETWORK_TIMEOUT, false),
        MailboxCommand::Drop { command } => match command {
            DropCommand::Set {
                socket,
                contact,
                label,
                relay_address,
                relay_key,
            } => (
                socket,
                Request::MailboxDropSet {
                    contact,
                    relay: MailboxRelay {
                        address: relay_address,
                        public_key: relay_key,
                    },
                    label,
                },
                LOCAL_TIMEOUT,
                false,
            ),
            DropCommand::Clear { socket, contact } => (
                socket,
                Request::MailboxDropClear { contact },
                LOCAL_TIMEOUT,
                false,
            ),
            DropCommand::Automatic { socket, contact } => (
                socket,
                Request::MailboxDropAutomatic { contact },
                LOCAL_TIMEOUT,
                false,
            ),
            DropCommand::ManualOnly { socket, contact } => (
                socket,
                Request::MailboxDropManualOnly { contact },
                LOCAL_TIMEOUT,
                false,
            ),
            DropCommand::Status { socket, contact } => (
                socket,
                Request::MailboxDropStatus { contact },
                LOCAL_TIMEOUT,
                false,
            ),
            DropCommand::Retry { socket, contact } => (
                socket,
                Request::MailboxDropRetry { contact },
                LOCAL_TIMEOUT,
                false,
            ),
            DropCommand::List { socket } => return list_drops(&socket).await,
        },
        MailboxCommand::Label { command } => match command {
            LabelCommand::Add {
                socket,
                label,
                contact,
            } => (
                socket,
                Request::MailboxAddLabel { label, contact },
                NETWORK_TIMEOUT,
                false,
            ),
            LabelCommand::Remove { socket, label } => (
                socket,
                Request::MailboxRemoveLabel { label },
                NETWORK_TIMEOUT,
                false,
            ),
            LabelCommand::List { socket } => {
                (socket, Request::MailboxListLabels, NETWORK_TIMEOUT, false)
            }
            LabelCommand::Contacts { socket } => {
                (socket, Request::MailboxContactLabels, LOCAL_TIMEOUT, false)
            }
        },
    };
    let reply = exchange(&socket, &request, wait).await?;
    if print_qr_card && let Some(card) = reply["card"].as_str() {
        print!("{}", qr::render(card)?);
    }
    println!("{reply}");
    Ok(())
}

/// List every drop-off. The node answers a page at a time (a full list does not fit one reply),
/// so the pages are fetched one after the other and printed as one list.
async fn list_drops(socket: &std::path::Path) -> Result<()> {
    let mut drops = Vec::new();
    let mut start: Option<NodeId> = None;
    loop {
        let reply = exchange(socket, &Request::MailboxDrops { start }, LOCAL_TIMEOUT).await?;
        let page = reply["drops"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("the node's drop-off list has no entries field"))?;
        drops.extend(page.iter().cloned());
        let Some(next) = reply["next"].as_str() else {
            break;
        };
        let next: NodeId = next.parse()?;
        // A page that makes no progress would loop for ever.
        ensure!(
            !page.is_empty() && Some(next) != start,
            "the node's drop-off list did not advance"
        );
        start = Some(next);
    }
    println!("{}", json!({"drops": drops}));
    Ok(())
}
