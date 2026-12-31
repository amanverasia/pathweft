<img src="assets/icon.svg" width="64" height="64" alt="">

# Pathweft

**Every path. One network.** An Estudely project. · [pathweft.com](https://pathweft.com/)

Pathweft is an open-source network that brings every path between devices together: Bluetooth LE, Wi-Fi, Direct Wi-Fi (Wi-Fi Aware and Wi-Fi Direct), the devices in between, and the internet through public relays (Nostr). It looks for a path, and when one is gone, it tries another. It needs no account, no central server of ours and no Google Play Services.

**One network for many apps.** Pathweft runs as one shared service on a device, so that independent apps can use the same paths instead of each building their own. The person decides which apps may use it and whom each one can reach. This interface is a preview.

**Chat is the first thing that runs on it.** The Android app has a built-in private chat for everyday use and testing. What travels today is mostly text messages and photos; larger things are planned.

Devices pass sealed messages on for each other and cannot read them. This is always on in the Android app and on by default on computers and relay devices.

## Status (0.3.32)

Pathweft is an active early-stage release for testing. Verified current capabilities are listed separately from future direction below.

- **Android `0.3.32` (test version: by invitation on Google Play, or as an [app file on GitHub](https://github.com/amanverasia/pathweft/releases); needs no Google Play Services; [getting started](docs/getting-started.md)):**
  - Names are saved on both phones when you add someone by code or link, and shown in the chat title, Chats and Network; a name you typed yourself is not overwritten. A photo as the first message makes a chat with the name on both phones, a preview and an unread count. No format change: chats and contacts stay, and 0.3.31 and 0.3.32 work together.
  - Network keeps one **Add a person** button, with the tabs **My code** and **Scan**; the camera is inside Scan, with Paste link or code below, and camera permission is asked only when you open Scan.
  - Direct Bluetooth connections stay direct more reliably.
  - Before sending, a photo opens full screen with Crop (free or square), Rotate, Draw, Text and Hide, and Undo. **Hide covers it for good**: the black part is in the photo that is sent. Your own photos no longer count as unread, and photo status words are short and clear.
  - Adding someone by link is tried again by itself when the last step fails for a moment. Corrected help texts and button names. Testing reports keep message and connection counts across a restart and count internet as internet; message details say "First sent over the internet".
  - Clean break: old saved chats, contacts and groups are cleared at the first start after the update, and people you had blocked are no longer blocked; identity, own name, terms and settings stay. Phones on 0.3.29 or older cannot exchange messages with it until both are updated. Messages show the time they were sent, also when they arrive late; replies, reactions and photos always work without checking the other phone first; every connection between phones uses Protected Links only.
  - Photos in chats: pick a photo, it is shrunk and its location details are removed. Photos go between phones near each other, also through a phone in between, not over internet chat; one waits until you are near. Tap a photo to open it full screen, **Save to gallery**, **Delete** on this phone only, or **Delete all photos** in Settings.
  - Ask to chat in Nearby: ask the writer of a note to chat; if they say yes both phones get each other's contact card and can write, and either can say not now. The request lasts 6 hours and **Let people ask to chat** can be turned off in Nearby settings.
  - Adding people: **Add a person** shows your code under **My code**, and scanning on the **Scan** tab; **Share link** and **Paste link or code** are there too. Near each other, one scan and 6 digits connects both phones and sets up the internet path. Far apart, one tap each by link finishes the connection by itself, with an optional 30-digit safety code that can be marked checked on each phone.
  - The unread counter of a one-to-one chat goes past 64; opening a chat on its newest message marks the whole chat read.
  - Bluetooth tries again after it is switched off and on or when a start did not finish; slow links no longer send texts twice, and a third Pathweft phone in reach no longer slows private texts to a minute.
  - From this version on, Pathweft tells you when an update is out (through Google Play, for apps installed from Play).
  - Known limit: this is a clean break. Old saved chats, contacts and groups are cleared at the first start after the update, while identity, own name, terms and settings stay; phones on 0.3.29 or older cannot exchange messages with it.
  - 1:1 and private group chat (up to 25 members locally, up to 8 over the internet), offline unread counts, mute, tappable links, private notifications (with optional names and Reply), message retraction, and search in all chats on the phone.
  - In chats with one person: replies with a quote, six reactions, and longer messages (up to 4,000 bytes, sent in parts).
  - Nearby: a public channel for short notes to the people around you, over Bluetooth and local Wi-Fi only, never over the internet. Anyone nearby can read the notes; phones drop them after 6 hours. On by default, and can be turned off.
  - Protected Links v1 (scrambled radio and LAN links), automatic path finding and experimental Double Ratchet forward secrecy, always on in the Android app.
  - Phone-to-phone Bluetooth LE with automatic scanning, dialling, and silent-link recovery.
  - Automatic Wi-Fi LAN discovery and router-free Direct Wi-Fi (Wi-Fi Aware and Wi-Fi Direct on Android 13+, without Location permission).
  - Node Map, offline relay mailboxes and invites, and the app-access approval interface (up to 32 contacts per grant, plus Groups permission).
  - Internet over Nostr relays (on by default in the Android app once the terms are agreed, and can be turned off; automatically pairs nearby contacts who both have it on, and supports custom/self-hosted relays).
  - Direct-connection (iroh) tests (on by default in the Android app, and can be turned off; they carry test data only, and real chats keep the existing route while mobile-to-mobile connection rates are measured).
  - Diagnostics for the test (required in test versions, after agreeing on the first screen; encrypted to the project; never message text, names, keys or location; removed before the public beta).
- **Desktop and multi-machine:** `A ↔ B ↔ C` LAN relay works on macOS and Linux; Bluetooth LE relay works across Mac, Linux, and Android.
- **Security and limits:** Pathweft uses established cryptographic primitives (`X25519`, `Ed25519`, `XSalsa20-Poly1305`, HKDF/HMAC-SHA256 via libsodium, plus NIP-44 v2 for the optional internet carrier). It has had informal reviews and parser fuzzing, **not** a formal independent cryptographic audit yet. Do not rely on Pathweft for sensitive or emergency messages. No iOS, LoRa, or full battery/range campaign yet.

## Where Pathweft is heading

*Planned direction — not yet built in `0.3.32`.*

- **Discover:** finding things and people nearby, building on Nearby.
- **More apps on one network:** Pathweft stays the shared network service on the device, so that independent community apps (starting with Estudely) can build on it with their own look, larger messages and community rooms.
- **From small crowds to everyday use:** start where people are in one place (campuses, meetups, communities) and grow toward everyday peer-to-peer apps, with the internet as one path among several.

## Run the local demos

Requires Rustup, Python 3, a C compiler, and Make. The repository pins Rust `1.100.0` in `rust-toolchain.toml`. The first build downloads dependencies and compiles libsodium.

```sh
python3 scripts/demo.py                              # three local nodes relay encrypted text
python3 scripts/discovery_demo.py                    # local on-demand route discovery
python3 scripts/mailbox_demo.py --discovered         # offline relay mailbox over discovered routes

cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all -- --check
```

`scripts/demo.py` creates temporary identities, starts three real node processes on localhost, checks delivery and receipts, malformed input, duplicates, relay opt-out, and failure when B stops, then cleans up.

## Documentation

Good starting points in this repository:

- [Getting started on Android](docs/getting-started.md)
- [Using Pathweft from your Android app](docs/app-library.md) (preview)
- [Desktop commands and configuration](docs/desktop.md)
- [Protocol, encryption, and limits](docs/protocol.md)
- [Protected Links v1 specification](docs/protected-links-spec.md)
- [Forward secrecy specification](docs/forward-secrecy-spec.md) and [guide](docs/sessions.md)
- [Discovery](docs/discovery.md)
- [Private groups](docs/groups.md)
- [Optional internet chat over Nostr relays](docs/internet-nostr-spec.md)
- [Relay mailbox guide](docs/relay-mailbox.md)
- [App interface](docs/app-interface.md) and [app protocol (version 1, preview)](docs/app-protocol.md)
- [Peer-to-peer reading list](docs/reading-list.md)

The specifications are working documents. They name internal reports and numbered decisions (such as `E-82` or `D-74`) that are not part of this repository.

## Repository layout

| Path | Why it exists |
|---|---|
| `README.md` | This front page. |
| `LICENSE` | Apache License 2.0. |
| `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml` | Rust workspace, locked dependencies, pinned toolchain (`1.100.0`). |
| `.gitignore` | Keeps build output, local state, and caches out of Git. |
| `assets/` | Project icon. |
| `branding/` | Interlace logo kit and brand assets. |
| `website/` | Source for `pathweft.com`, including the privacy policy and terms. |
| `crates/pathweft-core` | Transport-independent message, crypto, group, discovery, and forwarding core. |
| `crates/pathweft-node` | Shared node service (TCP, LAN, receipts, outbox, mailbox, groups, internet chat) used by desktop and Android. |
| `crates/pathweft-cli` | The `pathweft` desktop node and command-line tool. |
| `crates/pathweft-android` | JNI host that runs the Rust node inside the Android app. |
| `crates/pathweft-ble` | Bluetooth LE link adapter (Linux BlueZ and macOS CoreBluetooth). |
| `crates/pathweft-iroh-trial` | Direct-connection (iroh) test crate. |
| `android/app` | The Pathweft Android app (Kotlin: service, UI, radios). |
| `android/app-library` | Kotlin library for apps that want to use Pathweft (preview, not published). |
| `android/poc-chat` | Small chat app that uses Pathweft through app access. |
| `android/approval-probe` | Test app for the owner-approval flow. |
| `docs/` | Public specifications, guides, and the reading list. |
| `fastlane/` | Store metadata, screenshots, and release changelogs. |
| `fuzz/` | `cargo-fuzz` harnesses for core and node parsers. |
| `scripts/` | Local demos, reference checks, and build helpers. |

Created in [T3 Code](https://t3.codes).

## License

Pathweft's original code is licensed under the [Apache License 2.0](LICENSE).
