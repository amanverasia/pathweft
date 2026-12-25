<img src="assets/icon.svg" width="64" height="64" alt="">

# Pathweft

**Every path. One network.** An Estudely project.

Pathweft is an open-source networking platform that lets devices talk to each other directly over Bluetooth LE, a local network and, later, LoRa radio, and pass messages along through each other. Relaying is on by default; the Android app always relays, and desktops and relay devices can turn it off. No central server and no internet connection are needed. It is not a chat app: it is something other apps can build on.

## Status

Pathweft is an early prototype (0.1.0). Details and limits are in [CONTEXT.md](CONTEXT.md); everything still open is in [PENDING.md](PENDING.md).

- Encrypted text relays `A ↔ B ↔ C` over a local network on Mac and Linux, and on Android phones.
- Bluetooth LE relays work between a Mac, a Linux machine and an Android phone (a Pixel 9a and a de-Googled Moto g52 each tested in the middle). WAN stayed connected in every run; a router with its internet unplugged has not been tested.
- Offline relay mailboxes, invite codes, saved outgoing and incoming messages, contacts and discovery work in tests.
- Protected Links (scrambled radio and LAN links) and forward secrecy are on by default (built 14 December 2026, waiting for review; the owner can switch either off). Forward secrecy is experimental until an outside review.
- An informal independent security review took place on 22 Nov 2026 and its fixes are merged. It is not a formal audit; do not rely on Pathweft for anything sensitive yet.
- No LoRa, iOS, range or battery results yet.

## Quick start

Requires Rustup, Python 3, a C compiler and Make. The repository pins Rust 1.100.0. The first build downloads dependencies and builds libsodium.

```sh
python3 scripts/demo.py                                              # three local nodes relay encrypted text
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all -- --check
```

The demo creates temporary identities, starts three real node processes on localhost, checks delivery and receipts, malformed input, duplicates, relay opt-out and failure when B stops, then cleans up.

## Documentation

All documents are indexed in [docs/README.md](docs/README.md). Good starting points:

- [Desktop commands and configuration](docs/desktop.md)
- [Three-machine LAN test](docs/lan-test.md)
- [Android app, build and results](docs/android.md)
- [Bluetooth LE relaying](docs/ble-relay.md)
- [Protocol, encryption and limits](docs/protocol.md)
- [First-demo milestone](docs/first-demo.md)
- [Accepted decisions and build stages](PROJECT_PLAN.md)

## Repository layout

| Path | Why it exists |
|---|---|
| `README.md` | This front page. |
| `CONTEXT.md` | Short "start here" for people and agents: rules, facts, current state. |
| `PROJECT_PLAN.md` | The owner's accepted decisions and build stages. |
| `PENDING.md` | The one list of everything still open. |
| `AGENTS.md`, `CLAUDE.md` | Instructions for AI agents (log protocol, constraints, model settings). |
| `MESSAGES.md` | Shared agent coordination log (internal history) from 22 Nov 2026; older entries are in `docs/archive/`. |
| `LICENSE` | Apache License 2.0. |
| `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml` | Rust workspace, locked dependencies, pinned toolchain (1.100.0). |
| `.gitignore` | Keeps build output, local state and caches out of Git. |
| `assets/` | Project icon. |
| `crates/pathweft-core` | Transport-independent message, crypto and forwarding core. |
| `crates/pathweft-node` | Shared node service (TCP, receipts, outbox, mailbox) used by desktop and Android. |
| `crates/pathweft-cli` | The `pathweft` desktop node and command-line tool. |
| `crates/pathweft-android` | JNI host that runs the Rust node inside the Android app. |
| `crates/pathweft-ble` | Bluetooth LE link adapter (Linux BlueZ and macOS CoreBluetooth). |
| `android/app` | The Pathweft Android app (Kotlin: service, UI, radios). |
| `android/poc-chat` | Small chat app that uses Pathweft through app access. |
| `android/approval-probe` | Test app for the owner-approval flow. |
| `docs/` | Specifications, guides and test results ([index](docs/README.md)). |
| `docs/research/` | Research notes on Reticulum, Knit and others. |
| `docs/archive/` | Older agent log entries, moved word for word out of `MESSAGES.md`. |
| `scripts/` | Demos, device test runners and build helpers. |
| `work/` | Evidence reports, screenshots and the security review. |

Created in [T3 Code](https://t3.codes).

## License

Pathweft's original code is licensed under the [Apache License 2.0](LICENSE).
