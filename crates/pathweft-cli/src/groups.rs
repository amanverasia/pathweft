use anyhow::Result;
use clap::Subcommand;
use pathweft_core::{AppChannel, NodeId};
use pathweft_node::Request;
use std::{path::Path, time::Duration};

/// How long a group request may take on the local node (owner, 16 Dec 2026, D-61; 3 s before). A busy computer took
/// longer than 3 s to create a group (E-32).
pub(crate) const GROUP_WAIT: Duration = Duration::from_secs(10);

/// Requests that only read. Without an answer in time they can simply be asked again.
fn only_reads(request: &Request) -> bool {
    matches!(
        request,
        Request::GroupList { .. }
            | Request::GroupShow { .. }
            | Request::GroupExport { .. }
            | Request::GroupKeys { .. }
            | Request::GroupInvitations
            | Request::GroupRouteStatus { .. }
            | Request::GroupMessages { .. }
            | Request::GroupMessageOutbox { .. }
    )
}

/// A group request to the local node. No answer in time does not mean that nothing happened: the node may still carry
/// out a request that changes something, and then the error says so.
pub(crate) async fn ask(
    socket: &Path,
    request: &Request,
    wait: Duration,
) -> Result<serde_json::Value> {
    let answer = super::exchange(socket, request, wait).await;
    if only_reads(request) {
        return answer;
    }
    answer.map_err(|error| {
        if error.downcast_ref::<tokio::time::error::Elapsed>().is_none() {
            return error;
        }
        let waited = if wait >= Duration::from_secs(1) {
            format!("{} s", wait.as_secs())
        } else {
            format!("{} ms", wait.as_millis())
        };
        error.context(format!(
            "The node gave no answer within {waited}, but it may still carry this out. Look at the group before you try again."
        ))
    })
}

#[derive(Subcommand)]
pub(crate) enum GroupCommand {
    /// Stage a signed invitation for a pinned contact or an exact recipient card.
    Invite {
        group: NodeId,
        #[arg(long, conflicts_with = "card", required_unless_present = "card")]
        contact: Option<NodeId>,
        #[arg(long)]
        card: Option<String>,
        #[arg(long, default_value = "")]
        label: String,
        #[arg(long)]
        via: Option<std::net::SocketAddr>,
        /// Invitation lifetime in milliseconds (default and maximum: seven days).
        #[arg(long)]
        lifetime_ms: Option<u64>,
    },
    /// Import an invitation reference received from the inviter.
    InviteImport {
        reference: String,
        #[arg(long)]
        via: Option<std::net::SocketAddr>,
    },
    /// List staged invitations and their readiness for an owner decision.
    Invitations,
    InviteAccept {
        group: NodeId,
        offer: uuid::Uuid,
        /// The exact add event ID shown by `invitations`; the node refuses if it changed.
        #[arg(long)]
        add_event_id: Option<String>,
    },
    InviteDecline {
        group: NodeId,
        offer: uuid::Uuid,
    },
    /// Create a group with this node as its first admin.
    Create {
        name: String,
        channel: AppChannel,
    },
    /// List group IDs.
    List,
    /// Show members, event counts, conflicts and rejected events.
    Show {
        group: NodeId,
    },
    /// Add a pinned contact with an optional label.
    Add {
        group: NodeId,
        contact: NodeId,
        #[arg(long, default_value = "")]
        label: String,
    },
    /// Replace a member's identity with the identity in a public contact card.
    Replace {
        group: NodeId,
        old: NodeId,
        new_card: String,
    },
    Remove {
        group: NodeId,
        member: NodeId,
    },
    Promote {
        group: NodeId,
        member: NodeId,
    },
    Demote {
        group: NodeId,
        member: NodeId,
    },
    Leave {
        group: NodeId,
    },
    /// Export held events as hexadecimal strings in parent-first order.
    Export {
        group: NodeId,
    },
    /// List the replacement identities you may decide about (in one group, or in every group),
    /// or approve or reject one exact introduction.
    #[command(args_conflicts_with_subcommands = true)]
    Keys {
        /// Only this group.
        group: Option<NodeId>,
        #[command(subcommand)]
        decision: Option<KeyDecision>,
    },
    /// Delete this group's file, saved decisions and routes, and free its place under the
    /// 16-group limit. Refused while an operation on the group is running. Export the group
    /// first if you may want its history back. There is no undo.
    Forget {
        group: NodeId,
    },
    /// Give the direct address of a group member who is not a pinned contact, for this group
    /// only. The node must run with Protected Links on. The route is saved across restarts.
    /// The route also lets the node receive from this member for this group. It carries
    /// membership events, summaries and receipts over a separate group session once established.
    Route {
        group: NodeId,
        peer: NodeId,
        via: std::net::SocketAddr,
    },
    /// Show the route and forward-secrecy status of one group-only peer.
    RouteStatus {
        group: NodeId,
        peer: NodeId,
    },
    /// Remove a group route.
    RouteClear {
        group: NodeId,
        peer: NodeId,
    },
    /// Send a message to a group. It is signed now and copied to each pinned member as they can
    /// be reached; `outbox` shows how far each copy has got.
    Send {
        group: NodeId,
        text: String,
        /// How long unfinished copies are kept, in milliseconds (default one day, at most seven).
        #[arg(long)]
        lifetime_ms: Option<u64>,
        /// Relay hops each copy may take (1 to 8).
        #[arg(long)]
        hops: Option<u8>,
    },
    /// Retract one of your own messages, or any message when you are an admin.
    /// Copies the retraction to members; use forget-text to erase the local body.
    Retract {
        group: NodeId,
        /// The message ID as `messages` prints it (64 hex digits).
        message: String,
        #[arg(long)]
        lifetime_ms: Option<u64>,
        #[arg(long)]
        hops: Option<u8>,
    },
    /// List the messages this node holds for a group. Retracted text is never shown.
    Messages {
        group: NodeId,
    },
    /// Remove the local message text and stop further sends. Does not retract it for others.
    ForgetText {
        group: NodeId,
        message: String,
    },
    /// Erase the stored text of every group of one app, for an app that is no longer installed.
    /// Memberships, signed headers and retractions stay; waiting copies are stopped.
    ForgetApp {
        channel: AppChannel,
    },
    /// Show the group message outbox: per member delivery state and reasons.
    Outbox {
        /// Only this group.
        group: Option<NodeId>,
    },
    /// Cancel the copies of one outbox record that were never written. Copies already written
    /// are left to finish.
    Cancel {
        group: NodeId,
        message: String,
    },
    /// Forget a finished outbox record. A record with live copies is refused.
    OutboxForget {
        group: NodeId,
        message: String,
    },
    /// Ingest one to three hexadecimal event copies as if received from a pinned contact.
    Ingest {
        group: NodeId,
        contact: NodeId,
        #[arg(required = true)]
        events: Vec<String>,
    },
    /// Import one to three exported copies into a group this node already keeps, with this node
    /// as the supplier. Use it to repair a log from a retained export.
    RepairImport {
        group: NodeId,
        #[arg(required = true)]
        events: Vec<String>,
    },
}

/// A decision names the exact introduction: the group, the old ID, the new ID and the add event
/// ID, all as `group keys` prints them. Nothing else is changed: not the contact book, not
/// another group, not the block list.
#[derive(Subcommand)]
pub(crate) enum KeyDecision {
    /// Approve this replacement identity in this group only.
    Approve {
        group: NodeId,
        old: NodeId,
        new: NodeId,
        event: String,
    },
    /// Reject it. The rejection is kept and not asked again.
    Reject {
        group: NodeId,
        old: NodeId,
        new: NodeId,
        event: String,
    },
}

impl GroupCommand {
    fn request(self) -> Request {
        match self {
            Self::Keys {
                decision:
                    Some(KeyDecision::Approve {
                        group,
                        old,
                        new,
                        event,
                    }),
                ..
            } => Request::GroupKeyApprove {
                group,
                old,
                new,
                event,
            },
            Self::Keys {
                decision:
                    Some(KeyDecision::Reject {
                        group,
                        old,
                        new,
                        event,
                    }),
                ..
            } => Request::GroupKeyReject {
                group,
                old,
                new,
                event,
            },
            Self::Keys {
                group,
                decision: None,
            } => Request::GroupKeys { group, start: 0 },
            Self::Create { name, channel } => Request::GroupCreate { name, channel },
            Self::List => Request::GroupList { start: 0 },
            Self::Show { group } => Request::GroupShow { group, start: 0 },
            Self::Add {
                group,
                contact,
                label,
            } => Request::GroupAdd {
                group,
                contact,
                label,
            },
            Self::Replace {
                group,
                old,
                new_card,
            } => Request::GroupReplace {
                group,
                old,
                new_card,
            },
            Self::Remove { group, member } => Request::GroupRemove { group, member },
            Self::Promote { group, member } => Request::GroupPromote { group, member },
            Self::Demote { group, member } => Request::GroupDemote { group, member },
            Self::Leave { group } => Request::GroupLeave { group },
            Self::Export { group } => Request::GroupExport { group, start: 0 },
            Self::Invite {
                group,
                contact,
                card,
                label,
                via,
                lifetime_ms,
            } => Request::GroupInvite {
                group,
                contact,
                card,
                label,
                via,
                lifetime_ms,
            },
            Self::InviteImport { reference, via } => Request::GroupInviteImport { reference, via },
            Self::Invitations => Request::GroupInvitations,
            Self::InviteAccept {
                group,
                offer,
                add_event_id,
            } => Request::GroupInviteAccept {
                group,
                offer,
                add_event_id,
            },
            Self::InviteDecline { group, offer } => Request::GroupInviteDecline { group, offer },
            Self::Forget { group } => Request::GroupForget { group },
            Self::Route { group, peer, via } => Request::GroupRoute { group, peer, via },
            Self::RouteStatus { group, peer } => Request::GroupRouteStatus { group, peer },
            Self::RouteClear { group, peer } => Request::GroupRouteClear { group, peer },
            Self::Send {
                group,
                text,
                lifetime_ms,
                hops,
            } => Request::GroupMessageSend {
                group,
                text,
                lifetime_ms,
                hops,
            },
            Self::Retract {
                group,
                message,
                lifetime_ms,
                hops,
            } => Request::GroupMessageRetract {
                group,
                target: message,
                lifetime_ms,
                hops,
            },
            Self::Messages { group } => Request::GroupMessages { group, start: 0 },
            Self::ForgetText { group, message } => {
                Request::GroupMessageForgetText { group, message }
            }
            Self::ForgetApp { channel } => Request::GroupForgetApp { channel },
            Self::Outbox { group } => Request::GroupMessageOutbox { group, start: 0 },
            Self::Cancel { group, message } => Request::GroupMessageCancel { group, message },
            Self::OutboxForget { group, message } => Request::GroupMessageForget { group, message },
            Self::Ingest {
                group,
                contact,
                events,
            } => Request::GroupIngest {
                group,
                contact,
                events,
            },
            Self::RepairImport { group, events } => Request::GroupRepairImport { group, events },
        }
    }
}

pub(crate) async fn run(socket: &Path, command: GroupCommand) -> Result<()> {
    run_within(socket, command, GROUP_WAIT).await
}

async fn run_within(socket: &Path, command: GroupCommand, wait: Duration) -> Result<()> {
    let mut request = command.request();
    let mut result = ask(socket, &request, wait).await?;
    let field = match &request {
        Request::GroupInvite { .. } => {
            println!(
                "{}",
                result["reference"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("missing invitation reference"))?
            );
            return Ok(());
        }
        Request::GroupList { .. } => "groups",
        Request::GroupShow { .. } => "reports",
        Request::GroupExport { .. } => "events",
        Request::GroupKeys { .. } => "keys",
        Request::GroupMessages { .. } => "messages",
        Request::GroupMessageOutbox { .. } => "records",
        _ => {
            println!("{result}");
            return Ok(());
        }
    };
    let mut next = result.as_object_mut().unwrap().remove("next_start");
    while let Some(index) = next.and_then(|value| value.as_u64()) {
        match &mut request {
            Request::GroupList { start }
            | Request::GroupShow { start, .. }
            | Request::GroupExport { start, .. }
            | Request::GroupMessages { start, .. }
            | Request::GroupMessageOutbox { start, .. }
            | Request::GroupKeys { start, .. } => *start = usize::try_from(index)?,
            _ => unreachable!(),
        }
        // Only lists come in pages, so another page can simply be asked again.
        let mut page = super::exchange(socket, &request, wait).await?;
        let entries = page[field].as_array_mut().unwrap();
        result[field].as_array_mut().unwrap().append(entries);
        next = page.as_object_mut().unwrap().remove("next_start");
    }
    println!("{result}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    /// A node that takes a request and never answers, with its socket in a private folder as a real node keeps it.
    #[tokio::test]
    async fn a_change_without_an_answer_says_that_it_may_still_happen() {
        use std::os::unix::fs::PermissionsExt;
        let folder =
            std::env::temp_dir().join(format!("pw-cli-wait-{}-{}", std::process::id(), line!()));
        std::fs::create_dir(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = folder.join("control.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let silent = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });
        let wait = std::time::Duration::from_millis(100);
        let channel = "com.pathweft.app".parse().unwrap();
        let create = super::GroupCommand::Create {
            name: "Lake trip".into(),
            channel,
        };
        let error = super::run_within(&socket, create, wait).await.unwrap_err();
        let shown = format!("{error:?}");
        assert!(
            shown.starts_with(
                "The node gave no answer within 100 ms, but it may still carry this out."
            ),
            "{shown}"
        );
        assert!(shown.contains("local node request timed out"), "{shown}");
        // A list can simply be asked again.
        let list = super::run_within(&socket, super::GroupCommand::List, wait)
            .await
            .unwrap_err();
        assert_eq!(
            format!("{list:#}"),
            "local node request timed out: deadline has elapsed"
        );
        silent.abort();
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn group_commands_map_to_owner_requests() {
        let id = "01".repeat(32);
        let commands: &[(&str, &[&str])] = &[
            ("create", &["Team", "example.team"]),
            ("list", &[]),
            ("show", &[&id]),
            ("add", &[&id, &id, "--label", "friend"]),
            ("remove", &[&id, &id]),
            ("promote", &[&id, &id]),
            ("demote", &[&id, &id]),
            ("leave", &[&id]),
            ("export", &[&id]),
            ("forget", &[&id]),
            ("ingest", &[&id, &id, "ab"]),
            ("repair_import", &[&id, "ab", "cd"]),
            ("keys", &[]),
        ];
        for (verb, args) in commands {
            let name = verb.replace('_', "-");
            let command = super::super::Args::try_parse_from(
                ["pathweft", "group", "--socket", "control", name.as_str()]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
            .unwrap()
            .command;
            let super::super::Command::Group { command, .. } = command else {
                panic!("expected group")
            };
            let request = serde_json::to_value(command.request()).unwrap();
            assert_eq!(request["command"], format!("group_{verb}"));
        }
    }

    #[test]
    fn group_message_commands_map_to_owner_requests() {
        let (group, message) = ("01".repeat(32), "02".repeat(32));
        let parse = |args: &[&str]| {
            let command = super::super::Args::try_parse_from(
                ["pathweft", "group", "--socket", "control"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
            .unwrap()
            .command;
            let super::super::Command::Group { command, .. } = command else {
                panic!("expected group")
            };
            serde_json::to_value(command.request()).unwrap()
        };
        let sent = parse(&[
            "send",
            &group,
            "hello",
            "--hops",
            "3",
            "--lifetime-ms",
            "60000",
        ]);
        assert_eq!(sent["command"], "group_message_send");
        assert_eq!(sent["text"], "hello");
        assert_eq!(sent["hops"], 3);
        assert_eq!(sent["lifetime_ms"], 60000);
        let retract = parse(&["retract", &group, &message]);
        assert_eq!(retract["command"], "group_message_retract");
        assert_eq!(retract["target"], message);
        assert_eq!(parse(&["messages", &group])["command"], "group_messages");
        let outbox = parse(&["outbox"]);
        assert_eq!(outbox["command"], "group_message_outbox");
        assert!(outbox["group"].is_null());
        assert_eq!(parse(&["outbox", &group])["group"], group);
        assert_eq!(
            parse(&["cancel", &group, &message])["command"],
            "group_message_cancel"
        );
        assert_eq!(
            parse(&["outbox-forget", &group, &message])["command"],
            "group_message_forget"
        );
    }

    #[test]
    fn group_keys_commands_name_the_exact_introduction() {
        let (group, old, new) = ("01".repeat(32), "02".repeat(32), "03".repeat(32));
        let event = "04".repeat(32);
        let parse = |args: &[&str]| {
            let command = super::super::Args::try_parse_from(
                ["pathweft", "group", "--socket", "control", "keys"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
            .unwrap()
            .command;
            let super::super::Command::Group { command, .. } = command else {
                panic!("expected group")
            };
            serde_json::to_value(command.request()).unwrap()
        };
        let all = parse(&[]);
        assert_eq!(all["command"], "group_keys");
        assert!(all["group"].is_null());
        assert_eq!(parse(&[&group])["group"], group);
        for (verb, command) in [
            ("approve", "group_key_approve"),
            ("reject", "group_key_reject"),
        ] {
            let request = parse(&[verb, &group, &old, &new, &event]);
            assert_eq!(request["command"], command);
            assert_eq!(request["group"], group);
            assert_eq!(request["old"], old);
            assert_eq!(request["new"], new);
            assert_eq!(request["event"], event);
        }
    }
}
