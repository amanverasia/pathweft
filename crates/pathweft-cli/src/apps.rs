use super::{exchange, value_or_stdin};
use anyhow::{Context, Result};
use clap::Subcommand;
use pathweft_core::{AppChannel, DEFAULT_HOPS, NodeId};
use pathweft_node::{AppPass, AppRequest, MAX_WAIT_MS, Request, storage};
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::Duration,
};
use uuid::Uuid;

const LOCAL_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Subcommand)]
pub(super) enum OwnerCommand {
    List,
    /// Approve this request or replace the approved contact list.
    Approve {
        #[arg(long)]
        request_id: Uuid,
        /// Pinned contact node ID. Repeat for up to 32 distinct contacts.
        #[arg(long = "contact")]
        contacts: Vec<NodeId>,
    },
    /// Allow an approved app to read, send, retract and manage deliveries in its
    /// channel's groups, or take that permission away. It changes no contact.
    Groups {
        #[arg(long)]
        request_id: Uuid,
        /// Allow (`on`) or stop (`off`, the default) group access.
        #[arg(value_enum)]
        setting: GroupsSetting,
    },
    /// Deny a pending request or revoke a previously approved pass.
    Revoke {
        #[arg(long)]
        request_id: Uuid,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub(super) enum GroupsSetting {
    On,
    Off,
}

#[derive(Subcommand)]
pub(super) enum AppCommand {
    /// Ask the owner to approve this channel and save the pending pass.
    Request {
        #[arg(long)]
        channel: AppChannel,
    },
    /// Show this pass's access status (`none`, `pending` or `approved`), the protocol version
    /// and status, and the features the node supports. Works before approval, and without a
    /// pass file (the status is then `none`).
    Status,
    Send {
        #[arg(long)]
        to: NodeId,
        /// The text, or `-` to read it from standard input (keeps it out of the process list).
        #[arg(long)]
        message: String,
    },
    Queue {
        #[arg(long)]
        to: NodeId,
        /// The text, or `-` to read it from standard input (keeps it out of the process list).
        #[arg(long)]
        message: String,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1000..=MAX_WAIT_MS))]
        lifetime_ms: Option<u64>,
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=i64::from(DEFAULT_HOPS)))]
        hops: Option<u8>,
    },
    Outbox,
    /// List the groups of this app's own channel (needs the groups permission from the owner).
    GroupStatus,
    /// Create a group in this app's approved channel.
    GroupCreate {
        #[arg(long)]
        name: String,
    },
    /// Invite a granted contact. They must accept in Pathweft before joining.
    GroupAdd {
        #[arg(long)]
        group: NodeId,
        #[arg(long)]
        contact: NodeId,
    },
    /// Queue a message for the current members of this app's group.
    GroupSend {
        #[arg(long)]
        group: NodeId,
        /// Up to 512 UTF-8 bytes, or `-` to read from standard input.
        #[arg(long)]
        text: String,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1000..=MAX_WAIT_MS))]
        lifetime_ms: Option<u64>,
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=i64::from(DEFAULT_HOPS)))]
        hops: Option<u8>,
    },
    /// Queue a signed retraction of a visible message as its author or a group admin.
    GroupRetract {
        #[arg(long)]
        group: NodeId,
        #[arg(long)]
        target_msg_id: String,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1000..=MAX_WAIT_MS))]
        lifetime_ms: Option<u64>,
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=i64::from(DEFAULT_HOPS)))]
        hops: Option<u8>,
    },
    /// Show a page of visible messages. Use next_start for the next older page.
    GroupMessages {
        #[arg(long)]
        group: NodeId,
        #[arg(long, default_value_t = 0)]
        start: usize,
    },
    /// Read one visible message or retraction placeholder by its 64-hex-digit ID.
    GroupMessageRead {
        #[arg(long)]
        group: NodeId,
        #[arg(long)]
        message_id: String,
    },
    /// Remove a visible message from local chat and stop retries, without retracting it.
    GroupMessageForget {
        #[arg(long)]
        group: NodeId,
        #[arg(long)]
        message_id: String,
    },
    /// Show a page of per-member delivery states, without message text.
    GroupOutbox {
        #[arg(long)]
        group: NodeId,
        #[arg(long, default_value_t = 0)]
        start: usize,
    },
    /// Stop this record's queued copies that have never been written.
    GroupOutboxCancel {
        #[arg(long)]
        group: NodeId,
        #[arg(long)]
        message_id: String,
    },
    /// Remove a delivery record with no queued or in-flight copies. Keeps chat history.
    GroupOutboxForget {
        #[arg(long)]
        group: NodeId,
        #[arg(long)]
        message_id: String,
    },
    /// Cancel one of this app's own queued sends that has not been sent yet.
    OutboxCancel {
        #[arg(long)]
        message_id: Uuid,
    },
    /// Forget one of this app's own finished sends, which gives its outbox place back.
    OutboxForget {
        #[arg(long)]
        message_id: Uuid,
    },
    Inbox,
    Read {
        #[arg(long)]
        message_id: Uuid,
        /// The sender's node ID; needed only when two senders used this message ID.
        #[arg(long)]
        source: Option<NodeId>,
    },
    Forget {
        #[arg(long)]
        message_id: Uuid,
        /// The sender's node ID; needed only when two senders used this message ID.
        #[arg(long)]
        source: Option<NodeId>,
    },
}

pub(super) async fn manage(socket: &Path, command: OwnerCommand) -> Result<()> {
    let request = match command {
        OwnerCommand::List => {
            let mut apps = Vec::new();
            let mut start = None;
            let mut revision = None;
            let mut storage_error = false;
            loop {
                let mut page =
                    exchange(socket, &Request::AppList { start, revision }, LOCAL_TIMEOUT).await?;
                storage_error |= page["storage_error"] == true;
                apps.append(page["apps"].as_array_mut().context("missing app list")?);
                let Some(next) = page["next_start"].as_u64() else {
                    break;
                };
                let next = usize::try_from(next)?;
                anyhow::ensure!(
                    next == apps.len() && next > start.unwrap_or_default(),
                    "invalid app list offset"
                );
                start = Some(next);
                revision = Some(serde_json::from_value(page["revision"].take())?);
            }
            println!("{}", json!({"apps": apps, "storage_error": storage_error}));
            return Ok(());
        }
        OwnerCommand::Approve {
            request_id,
            contacts,
        } => Request::AppApprove {
            request_id,
            contacts,
        },
        OwnerCommand::Groups {
            request_id,
            setting,
        } => Request::AppGroups {
            request_id,
            enabled: matches!(setting, GroupsSetting::On),
        },
        OwnerCommand::Revoke { request_id } => Request::AppRevoke { request_id },
    };
    println!("{}", exchange(socket, &request, LOCAL_TIMEOUT).await?);
    Ok(())
}

pub(super) async fn run(socket: &Path, pass_file: &Path, command: AppCommand) -> Result<()> {
    let pass_file = std::path::absolute(pass_file)?;
    if matches!(command, AppCommand::GroupStatus) {
        return group_status(socket, &pass_file).await;
    }
    let request = match command {
        AppCommand::Request { channel } => {
            return request_access(socket, &pass_file, channel).await;
        }
        AppCommand::Status => AppRequest::AccessStatus {
            pass: AppPass::load_optional(&pass_file)?,
        },
        AppCommand::Send { to, message } => AppRequest::Send {
            pass: AppPass::load(&pass_file)?,
            to,
            message: value_or_stdin(message)?,
        },
        AppCommand::Queue {
            to,
            message,
            lifetime_ms,
            hops,
        } => AppRequest::Queue {
            pass: AppPass::load(&pass_file)?,
            to,
            message: value_or_stdin(message)?,
            lifetime_ms,
            hops,
        },
        AppCommand::GroupStatus => unreachable!("handled above"),
        AppCommand::GroupCreate { name } => AppRequest::GroupCreate {
            pass: AppPass::load(&pass_file)?,
            name,
        },
        AppCommand::GroupAdd { group, contact } => AppRequest::GroupAdd {
            pass: AppPass::load(&pass_file)?,
            group,
            contact,
        },
        AppCommand::GroupSend {
            group,
            text,
            lifetime_ms,
            hops,
        } => AppRequest::GroupSend {
            pass: AppPass::load(&pass_file)?,
            group,
            text: value_or_stdin(text)?,
            lifetime_ms,
            hops,
        },
        AppCommand::GroupRetract {
            group,
            target_msg_id,
            lifetime_ms,
            hops,
        } => AppRequest::GroupRetract {
            pass: AppPass::load(&pass_file)?,
            group,
            target_msg_id,
            lifetime_ms,
            hops,
        },
        AppCommand::GroupMessages { group, start } => AppRequest::GroupMessages {
            pass: AppPass::load(&pass_file)?,
            group,
            start,
        },
        AppCommand::GroupMessageRead { group, message_id } => AppRequest::GroupMessageRead {
            pass: AppPass::load(&pass_file)?,
            group,
            message_id,
        },
        AppCommand::GroupMessageForget { group, message_id } => AppRequest::GroupMessageForget {
            pass: AppPass::load(&pass_file)?,
            group,
            message_id,
        },
        AppCommand::GroupOutbox { group, start } => AppRequest::GroupOutbox {
            pass: AppPass::load(&pass_file)?,
            group,
            start,
        },
        AppCommand::GroupOutboxCancel { group, message_id } => AppRequest::GroupOutboxCancel {
            pass: AppPass::load(&pass_file)?,
            group,
            message_id,
        },
        AppCommand::GroupOutboxForget { group, message_id } => AppRequest::GroupOutboxForget {
            pass: AppPass::load(&pass_file)?,
            group,
            message_id,
        },
        AppCommand::Outbox => AppRequest::Outbox {
            pass: AppPass::load(&pass_file)?,
        },
        AppCommand::OutboxCancel { message_id } => AppRequest::OutboxCancel {
            pass: AppPass::load(&pass_file)?,
            message_id,
        },
        AppCommand::OutboxForget { message_id } => AppRequest::OutboxForget {
            pass: AppPass::load(&pass_file)?,
            message_id,
        },
        AppCommand::Inbox => AppRequest::Inbox {
            pass: AppPass::load(&pass_file)?,
        },
        AppCommand::Read { message_id, source } => AppRequest::InboxRead {
            pass: AppPass::load(&pass_file)?,
            message_id,
            source,
        },
        AppCommand::Forget { message_id, source } => AppRequest::InboxForget {
            pass: AppPass::load(&pass_file)?,
            message_id,
            source,
        },
    };
    println!(
        "{}",
        exchange(socket, &request, Duration::from_secs(6)).await?
    );
    Ok(())
}

/// Read every page of the app's group status and print them together.
async fn group_status(socket: &Path, pass_file: &Path) -> Result<()> {
    let mut start = 0_usize;
    let mut groups = Vec::new();
    loop {
        let mut page = exchange(
            socket,
            &AppRequest::GroupStatus {
                pass: AppPass::load(pass_file)?,
                start,
            },
            Duration::from_secs(6),
        )
        .await?;
        if let Some(rows) = page["groups"].as_array_mut() {
            groups.append(rows);
        }
        match page["next_start"].as_u64() {
            Some(next) => start = usize::try_from(next)?,
            None => break,
        }
    }
    println!("{}", json!({"groups": groups}));
    Ok(())
}

async fn request_access(socket: &Path, path: &Path, channel: AppChannel) -> Result<()> {
    let parent = path.parent().context("app pass needs a parent directory")?;
    storage::private_directory(parent)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .context("create new app pass file")?;
    let opened = file.metadata()?;
    let result: Result<Uuid> = async {
        let mut reply = exchange(
            socket,
            &AppRequest::RequestAccess { channel },
            LOCAL_TIMEOUT,
        )
        .await?;
        let id: Uuid =
            serde_json::from_value(reply["request_id"].take()).context("missing app request ID")?;
        (|| -> Result<()> {
            let pass: AppPass =
                serde_json::from_value(reply["pass"].take()).context("invalid issued app pass")?;
            pass.write(&mut file)?;
            file.sync_all()?;
            fs::File::open(parent)?.sync_all()?;
            Ok(())
        })()
        .with_context(|| format!("could not save app pass; owner can revoke request {id}"))?;
        Ok(id)
    }
    .await;

    if result.is_err()
        && let Ok(current) = fs::symlink_metadata(path)
        && opened.ino() == current.ino()
        && opened.dev() == current.dev()
    {
        let _ = fs::remove_file(path);
    }
    let id = result?;
    println!("{}", json!({"request_id": id, "approved": false}));
    Ok(())
}
