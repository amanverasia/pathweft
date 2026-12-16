//! `pathweft feed`: announcement feeds. Each command runs in one mode, chosen
//! with exactly one of two flags. `--dir` works on the feed directory's files and
//! is refused while a running node holds that directory. `--socket` sends the
//! request to a running node.

use crate::qr;
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use pathweft_core::{FeedCard, FeedPostKind, FeedPublicKey, IngestOutcome};
use pathweft_node::feeds::{
    FeedPublisher, Following, check_no_running_node, encode_hex, process_mono_ms, wall_clock_ms,
};
use pathweft_node::{PublishKind, Request};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const NODE_REQUEST_WAIT: Duration = Duration::from_secs(15);

/// Where a command works: the feed directory's files, or a running node's socket.
#[derive(Args)]
#[group(required = true, multiple = false)]
pub(super) struct Location {
    /// Work on the feed directory's files. Refused while a running node holds it.
    #[arg(long)]
    dir: Option<PathBuf>,
    /// Send the request to a running node's control socket instead.
    #[arg(long)]
    socket: Option<PathBuf>,
}

enum Mode {
    Files(PathBuf),
    Node(PathBuf),
}

impl Location {
    fn mode(self) -> Result<Mode> {
        match (self.dir, self.socket) {
            (Some(dir), None) => {
                check_no_running_node(&dir)?;
                Ok(Mode::Files(dir))
            }
            (None, Some(socket)) => Ok(Mode::Node(socket)),
            _ => bail!("give exactly one of --dir or --socket"),
        }
    }
}

#[derive(Subcommand)]
pub(super) enum FeedCommand {
    /// Create a feed key and counter in a directory. Prints the card and feed ID.
    New {
        #[command(flatten)]
        location: Location,
        /// Label shown to readers (1-32 ASCII letters, digits, '_' or '-'). Untrusted for readers.
        #[arg(long)]
        name: Option<String>,
    },
    /// Print the feed card, optionally with a terminal QR code.
    Card {
        #[command(flatten)]
        location: Location,
        /// Also print the card as a terminal QR code.
        #[arg(long)]
        qr: bool,
    },
    /// Follow a feed from its card text. Accepts only feed cards.
    Follow {
        #[command(flatten)]
        location: Location,
        #[arg(long)]
        card: String,
    },
    /// Stop following a feed and forget its held posts.
    Unfollow {
        #[command(flatten)]
        location: Location,
        /// The feed's 64-hex public key.
        #[arg(long)]
        key: String,
    },
    /// List followed feeds with labels, visible post counts and conflict warnings.
    List {
        #[command(flatten)]
        location: Location,
    },
    /// Sign a new post and print its exact bytes as lowercase hex.
    Post {
        #[command(flatten)]
        location: Location,
        #[arg(long)]
        text: String,
        /// How long the post stays valid (1 second to 7 days).
        #[arg(long, default_value_t = 86_400, value_parser = clap::value_parser!(u64).range(1..=604_800))]
        lifetime_seconds: u64,
        /// Handoffs the post may make, 1 to 3 (default 3). Needs --socket.
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=3))]
        hops: Option<u8>,
    },
    /// Sign a correction that replaces the shown text of an earlier post. Prints hex.
    Correct {
        #[command(flatten)]
        location: Location,
        /// Number of the earlier post (at least 1).
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        target: u64,
        #[arg(long)]
        text: String,
    },
    /// Sign a retraction that hides an earlier post. Prints hex.
    Retract {
        #[command(flatten)]
        location: Location,
        /// Number of the earlier post (at least 1).
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        target: u64,
    },
    /// Verify one post given as hex and apply it to the followed feeds.
    Ingest {
        #[command(flatten)]
        location: Location,
        #[arg(long)]
        hex: String,
    },
    /// Show the visible posts of a followed feed, with a loud warning on conflicts.
    Read {
        #[command(flatten)]
        location: Location,
        /// The feed's 64-hex public key.
        #[arg(long)]
        key: String,
    },
}

fn conflict_warning(numbers: &[u64]) -> Option<String> {
    (!numbers.is_empty()).then(|| {
        let listed: Vec<String> = numbers.iter().map(u64::to_string).collect();
        format!(
            "this feed signed two different posts with number {}; its key may be compromised",
            listed.join(", ")
        )
    })
}

fn key_arg(text: &str) -> Result<FeedPublicKey> {
    Ok(text.parse()?)
}

/// One request to the running node, with the node's result or its error.
async fn node(socket: &Path, request: Request) -> Result<Value> {
    super::exchange(socket, &request, NODE_REQUEST_WAIT).await
}

pub(super) async fn run(command: FeedCommand) -> Result<()> {
    // Monotonic time for held items; each command starts near zero (see process_mono_ms).
    let mono = process_mono_ms();
    match command {
        FeedCommand::New { location, name } => match location.mode()? {
            Mode::Files(dir) => {
                let card = FeedPublisher::create(&dir, name)?;
                println!(
                    "{}",
                    json!({"feed_id": card.key.feed_id().to_string(), "card": card.to_string()})
                );
            }
            Mode::Node(socket) => {
                let result = node(&socket, Request::FeedNew { name }).await?;
                println!("{result}");
            }
        },
        FeedCommand::Card {
            location,
            qr: show_qr,
        } => {
            let card = match location.mode()? {
                Mode::Files(dir) => FeedPublisher::open(&dir)?.card()?.to_string(),
                Mode::Node(socket) => {
                    let result = node(&socket, Request::FeedCard).await?;
                    result["card"]
                        .as_str()
                        .context("node did not return the feed card")?
                        .to_owned()
                }
            };
            if show_qr {
                print!("{}", qr::render(&card)?);
            }
            println!("{card}");
        }
        FeedCommand::Follow { location, card } => match location.mode()? {
            Mode::Files(dir) => {
                let card = FeedCard::parse(&card)?;
                Following::open(&dir, mono)?.follow(&card, mono)?;
                println!(
                    "{}",
                    json!({"followed": card.key.to_string(), "feed_id": card.key.feed_id().to_string(), "name": card.name})
                );
            }
            Mode::Node(socket) => {
                let result = node(&socket, Request::FeedFollow { card }).await?;
                println!("{result}");
            }
        },
        FeedCommand::Unfollow { location, key } => match location.mode()? {
            Mode::Files(dir) => {
                let key = key_arg(&key)?;
                Following::open(&dir, mono)?.unfollow(key, mono)?;
                println!("{}", json!({"unfollowed": key.to_string()}));
            }
            Mode::Node(socket) => {
                let result = node(&socket, Request::FeedUnfollow { key }).await?;
                println!("{result}");
            }
        },
        FeedCommand::List { location } => match location.mode()? {
            Mode::Files(dir) => {
                let following = Following::open(&dir, mono)?;
                let feeds: Vec<Value> = following
                    .followed()
                    .iter()
                    .map(|(key, name)| {
                        let conflicts = following.conflicts(key);
                        json!({
                            "key": key.to_string(),
                            "feed_id": key.feed_id().to_string(),
                            "name": name,
                            "posts": following.visible(key).len(),
                            "warning": conflict_warning(&conflicts),
                        })
                    })
                    .collect();
                println!("{}", Value::Array(feeds));
            }
            Mode::Node(socket) => {
                let result = node(&socket, Request::FeedList).await?;
                println!("{result}");
            }
        },
        FeedCommand::Post {
            location,
            text,
            lifetime_seconds,
            hops,
        } => match location.mode()? {
            Mode::Files(dir) => {
                ensure!(
                    hops.is_none(),
                    "--hops needs --socket: a running node applies the reach"
                );
                let post = FeedPublisher::open(&dir)?.publish(
                    FeedPostKind::Post,
                    0,
                    &text,
                    Some(lifetime_seconds * 1000),
                    wall_clock_ms()?,
                )?;
                println!("{}", encode_hex(&post.bytes));
            }
            Mode::Node(socket) => {
                let result = node(
                    &socket,
                    Request::FeedPublish {
                        kind: PublishKind::Post,
                        target: 0,
                        text,
                        hops,
                        lifetime_ms: Some(lifetime_seconds * 1000),
                    },
                )
                .await?;
                println!("{}", post_hex(&result)?);
            }
        },
        FeedCommand::Correct {
            location,
            target,
            text,
        } => match location.mode()? {
            Mode::Files(dir) => {
                let post = FeedPublisher::open(&dir)?.publish(
                    FeedPostKind::Correction,
                    target,
                    &text,
                    None,
                    wall_clock_ms()?,
                )?;
                println!("{}", encode_hex(&post.bytes));
            }
            Mode::Node(socket) => {
                let result = node(
                    &socket,
                    Request::FeedPublish {
                        kind: PublishKind::Correction,
                        target,
                        text,
                        hops: None,
                        lifetime_ms: None,
                    },
                )
                .await?;
                println!("{}", post_hex(&result)?);
            }
        },
        FeedCommand::Retract { location, target } => match location.mode()? {
            Mode::Files(dir) => {
                let post = FeedPublisher::open(&dir)?.publish(
                    FeedPostKind::Retraction,
                    target,
                    "",
                    None,
                    wall_clock_ms()?,
                )?;
                println!("{}", encode_hex(&post.bytes));
            }
            Mode::Node(socket) => {
                let result = node(
                    &socket,
                    Request::FeedPublish {
                        kind: PublishKind::Retraction,
                        target,
                        text: String::new(),
                        hops: None,
                        lifetime_ms: None,
                    },
                )
                .await?;
                println!("{}", post_hex(&result)?);
            }
        },
        FeedCommand::Ingest { location, hex } => match location.mode()? {
            Mode::Files(dir) => {
                let mut following = Following::open(&dir, mono)?;
                // The CLI host has a trusted wall clock, so expired posts are dropped on arrival.
                let outcome = following.ingest_hex(&hex, Some(wall_clock_ms()?), mono)?;
                let warning = (outcome == IngestOutcome::Conflict).then_some(
                    "a held post has this number but different bytes; the feed's key may be compromised",
                );
                println!(
                    "{}",
                    json!({"outcome": format!("{outcome:?}"), "warning": warning})
                );
            }
            Mode::Node(socket) => {
                let result = node(&socket, Request::FeedIngest { hex }).await?;
                println!("{result}");
            }
        },
        FeedCommand::Read { location, key } => match location.mode()? {
            Mode::Files(dir) => {
                let key = key_arg(&key)?;
                let mut following = Following::open(&dir, mono)?;
                let name = following
                    .followed()
                    .into_iter()
                    .find(|(followed, _)| *followed == key)
                    .map(|(_, name)| name);
                ensure!(name.is_some(), "this feed is not followed");
                following.prune(wall_clock_ms()?, mono)?;
                let warning = conflict_warning(&following.conflicts(&key));
                if let Some(warning) = &warning {
                    eprintln!("WARNING: {warning}");
                }
                let posts: Vec<Value> = following
                    .visible(&key)
                    .iter()
                    .map(|post| {
                        json!({
                            "number": post.number,
                            "text": post.text,
                            "corrected": post.corrected,
                            "published_ms": post.published_ms,
                            "expires_ms": post.expires_ms,
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    json!({
                        "key": key.to_string(),
                        "feed_id": key.feed_id().to_string(),
                        "name": name.flatten(),
                        "warning": warning,
                        "posts": posts,
                    })
                );
            }
            Mode::Node(socket) => {
                let result = node(&socket, Request::FeedRead { key }).await?;
                if let Some(warning) = result["warning"].as_str() {
                    eprintln!("WARNING: {warning}");
                }
                println!("{result}");
            }
        },
    }
    Ok(())
}

/// The post's hex from a node's publish result.
fn post_hex(result: &Value) -> Result<&str> {
    result["post"]
        .as_str()
        .context("node did not return the signed post")
}
