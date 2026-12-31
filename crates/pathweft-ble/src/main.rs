//! `pathweft-ble`: experimental Bluetooth LE link adapter.
//! Linux and macOS: `serve` (advertise/accept) or `connect` (scan/dial).
//! macOS must run from an app bundle with Bluetooth permission.

use anyhow::Result;
use clap::{Parser, Subcommand};
use pathweft_ble::bridge::{AdapterRole, Events, LinkTarget, RawPipeConfig, ServeTargets};
use std::{path::PathBuf, sync::Arc};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Advertise and accept LE L2CAP links, bridging them to the local node.
    Serve {
        /// Private Unix domain socket of the local node for protected raw-pipe mode.
        #[arg(long)]
        adapter_socket: PathBuf,
        /// Logical slot name(s) in raw-pipe mode (up to 2, defaults to `ble-0`).
        #[arg(long)]
        slot: Vec<String>,
        /// Optional 128-hex public relay key pinned for inbound raw-pipe links.
        #[arg(long)]
        expected_peer: Option<String>,
    },
    /// Find a Pathweft advertiser, keep one LE L2CAP link to it, and bridge it to the local node.
    Connect {
        /// Private Unix domain socket of the local node for protected raw-pipe mode.
        #[arg(long)]
        adapter_socket: PathBuf,
        /// Logical slot name in raw-pipe mode (defaults to `ble-0`).
        #[arg(long)]
        slot: Option<String>,
        /// Optional 128-hex public relay key pinned for the connected raw-pipe link.
        #[arg(long)]
        expected_peer: Option<String>,
        /// Linux: optionally restrict discovery to this Bluetooth address.
        #[arg(long)]
        peer: Option<String>,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Serve(ServeTargets),
    Connect {
        target: LinkTarget,
        peer: Option<String>,
    },
}

fn resolve_command(command: Command) -> Result<Action> {
    match command {
        Command::Serve {
            adapter_socket,
            slot,
            expected_peer,
        } => {
            let slots = if slot.is_empty() {
                vec!["ble-0".to_owned()]
            } else {
                slot
            };
            let targets = ServeTargets {
                socket: adapter_socket,
                slots,
                expected_peer,
            };
            targets.validate()?;
            Ok(Action::Serve(targets))
        }
        Command::Connect {
            adapter_socket,
            slot,
            expected_peer,
            peer,
        } => {
            let target = LinkTarget {
                config: RawPipeConfig {
                    socket: adapter_socket,
                    role: AdapterRole::Initiator,
                    slot: slot.unwrap_or_else(|| "ble-0".to_owned()),
                    expected_peer,
                },
            };
            target.validate()?;
            Ok(Action::Connect { target, peer })
        }
    }
}

fn main() -> Result<()> {
    let events: Events = Arc::new(|event, details| {
        println!(
            "{}",
            serde_json::json!({ "event": event, "details": details })
        );
    });
    let action = resolve_command(Cli::parse().command)?;
    events(
        "process_started",
        serde_json::json!({"pid":std::process::id()}),
    );
    match action {
        Action::Serve(targets) => serve(targets, events),
        Action::Connect { target, peer } => connect(target, peer, events),
    }
}

#[cfg(target_os = "linux")]
fn serve(targets: ServeTargets, events: Events) -> Result<()> {
    tokio::runtime::Runtime::new()?.block_on(async {
        tokio::select! {
            result = pathweft_ble::bluez::serve(targets, events) => result,
            _ = tokio::signal::ctrl_c() => Ok(()),
        }
    })
}

#[cfg(target_os = "macos")]
fn serve(targets: ServeTargets, events: Events) -> Result<()> {
    pathweft_ble::macos_peripheral::serve(targets, events)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn serve(_: ServeTargets, _: Events) -> Result<()> {
    anyhow::bail!("`serve` is implemented for macOS and Linux only")
}

#[cfg(target_os = "macos")]
fn connect(target: LinkTarget, peer: Option<String>, events: Events) -> Result<()> {
    ensure!(
        peer.is_none(),
        "--peer is currently supported on Linux only"
    );
    pathweft_ble::macos::connect(target, events)
}

#[cfg(target_os = "linux")]
fn connect(target: LinkTarget, peer: Option<String>, events: Events) -> Result<()> {
    let peer = peer.map(|value| value.parse()).transpose()?;
    tokio::runtime::Runtime::new()?.block_on(async {
        tokio::select! {
            result = pathweft_ble::bluez::connect(target, peer, events) => result,
            _ = tokio::signal::ctrl_c() => Ok(()),
        }
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn connect(_: LinkTarget, _: Option<String>, _: Events) -> Result<()> {
    anyhow::bail!("`connect` is implemented for macOS and Linux only")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_peer_hex() -> String {
        format!("{}{}", "1".repeat(64), "a".repeat(64))
    }

    #[test]
    fn resolves_raw_pipe_serve_and_connect_modes() {
        let cli = Cli::try_parse_from([
            "pathweft-ble",
            "serve",
            "--adapter-socket",
            "/tmp/node/adapter.sock",
        ])
        .unwrap();
        assert_eq!(
            resolve_command(cli.command).unwrap(),
            Action::Serve(ServeTargets {
                socket: PathBuf::from("/tmp/node/adapter.sock"),
                slots: vec!["ble-0".into()],
                expected_peer: None,
            })
        );

        let peer_hex = sample_peer_hex();
        let cli = Cli::try_parse_from([
            "pathweft-ble",
            "serve",
            "--adapter-socket",
            "/tmp/node/adapter.sock",
            "--slot",
            "ble-a",
            "--slot",
            "ble-b",
            "--expected-peer",
            &peer_hex,
        ])
        .unwrap();
        assert_eq!(
            resolve_command(cli.command).unwrap(),
            Action::Serve(ServeTargets {
                socket: PathBuf::from("/tmp/node/adapter.sock"),
                slots: vec!["ble-a".into(), "ble-b".into()],
                expected_peer: Some(peer_hex.clone()),
            })
        );

        let cli = Cli::try_parse_from([
            "pathweft-ble",
            "connect",
            "--adapter-socket",
            "/tmp/node/adapter.sock",
        ])
        .unwrap();
        assert_eq!(
            resolve_command(cli.command).unwrap(),
            Action::Connect {
                target: LinkTarget {
                    config: RawPipeConfig {
                        socket: PathBuf::from("/tmp/node/adapter.sock"),
                        role: AdapterRole::Initiator,
                        slot: "ble-0".into(),
                        expected_peer: None,
                    },
                },
                peer: None,
            }
        );

        let cli = Cli::try_parse_from([
            "pathweft-ble",
            "connect",
            "--adapter-socket",
            "/tmp/node/adapter.sock",
            "--slot",
            "127.0.0.1:47101",
            "--expected-peer",
            &peer_hex,
            "--peer",
            "11:22:33:44:55:66",
        ])
        .unwrap();
        assert_eq!(
            resolve_command(cli.command).unwrap(),
            Action::Connect {
                target: LinkTarget {
                    config: RawPipeConfig {
                        socket: PathBuf::from("/tmp/node/adapter.sock"),
                        role: AdapterRole::Initiator,
                        slot: "127.0.0.1:47101".into(),
                        expected_peer: Some(peer_hex),
                    },
                },
                peer: Some("11:22:33:44:55:66".into()),
            }
        );
    }

    #[test]
    fn old_unprotected_cli_options_are_gone() {
        for argv in [
            vec!["pathweft-ble", "serve"],
            vec!["pathweft-ble", "connect"],
            vec!["pathweft-ble", "serve", "--slot", "ble-0"],
            vec![
                "pathweft-ble",
                "serve",
                "--local",
                "127.0.0.1:41001",
                "--node",
                "127.0.0.1:42000",
            ],
            vec![
                "pathweft-ble",
                "serve",
                "--adapter-socket",
                "/tmp/a.sock",
                "--local",
                "127.0.0.1:41001",
            ],
            vec![
                "pathweft-ble",
                "connect",
                "--local",
                "127.0.0.1:41001",
                "--node",
                "127.0.0.1:42000",
            ],
            vec![
                "pathweft-ble",
                "connect",
                "--adapter-socket",
                "/tmp/a.sock",
                "--node",
                "127.0.0.1:42000",
            ],
        ] {
            assert!(
                Cli::try_parse_from(&argv).is_err(),
                "old option accepted for {:?}",
                argv
            );
        }
    }

    #[test]
    fn rejects_invalid_cli_arguments() {
        let upper = "A".repeat(128);
        let zeros = "0".repeat(128);
        let invalid_invocations: Vec<Vec<&str>> = vec![
            // Duplicate or too many slots in serve
            vec![
                "pathweft-ble",
                "serve",
                "--adapter-socket",
                "/tmp/a.sock",
                "--slot",
                "ble-0",
                "--slot",
                "ble-0",
            ],
            vec![
                "pathweft-ble",
                "serve",
                "--adapter-socket",
                "/tmp/a.sock",
                "--slot",
                "s1",
                "--slot",
                "s2",
                "--slot",
                "s3",
            ],
            // Invalid slot chars (empty or whitespace)
            vec![
                "pathweft-ble",
                "connect",
                "--adapter-socket",
                "/tmp/a.sock",
                "--slot",
                "",
            ],
            vec![
                "pathweft-ble",
                "connect",
                "--adapter-socket",
                "/tmp/a.sock",
                "--slot",
                "bad slot",
            ],
            // Invalid expected-peer (short, uppercase, all-zero half)
            vec![
                "pathweft-ble",
                "connect",
                "--adapter-socket",
                "/tmp/a.sock",
                "--expected-peer",
                "abcd",
            ],
            vec![
                "pathweft-ble",
                "connect",
                "--adapter-socket",
                "/tmp/a.sock",
                "--expected-peer",
                &upper,
            ],
            vec![
                "pathweft-ble",
                "connect",
                "--adapter-socket",
                "/tmp/a.sock",
                "--expected-peer",
                &zeros,
            ],
        ];
        for argv in &invalid_invocations {
            let cli = Cli::try_parse_from(argv).unwrap();
            assert!(
                resolve_command(cli.command).is_err(),
                "expected error for {:?}",
                argv
            );
        }
    }
}
