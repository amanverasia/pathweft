<img src="assets/icon.svg" width="64" height="64" alt="">

# Pathweft

**Every path. One network.** An Estudely project. · [pathweft.com](https://pathweft.com/)

Pathweft is an open-source network that brings every path between devices together: Bluetooth LE, Wi-Fi, Direct Wi-Fi (Wi-Fi Aware and Wi-Fi Direct), the devices in between, and the internet through public relays (Nostr). It looks for a path, and when one is gone, it tries another. It needs no account, no central server of ours and no Google Play Services.

**One network for many apps.** Pathweft runs as one shared service on a device, so that independent apps can use the same paths instead of each building their own. The person decides which apps may use it and whom each one can reach. This interface is a preview.

**Chat is the first thing that runs on it.** The Android app has a built-in private chat for everyday use and testing. What travels today is text messages, photos and small pages without scripts; larger things are planned.

Devices pass sealed messages on for each other and cannot read them. This is always on in the Android app and on by default on computers and relay devices.

## Status (0.3.39)

Pathweft is an active early-stage release for testing. Verified current capabilities are listed separately from future direction below.

- **Android `0.3.39` (test version: by invitation on Google Play, or as an [app file on GitHub](https://github.com/amanverasia/pathweft/releases); needs no Google Play Services; [getting started](docs/getting-started.md)):**
  - Contacts' pages now load ahead more reliably over Wi-Fi: a phone tries again by itself when Wi-Fi comes back, and with several contacts or pages all of them load one after the other instead of waiting for the contact's next message. Loading ahead still never uses mobile data. No new permissions; the privacy page (2 January 2027) and terms are unchanged (Terms version 6), so nobody is asked to agree again. Checked on virtual phones: update in place from 0.3.38, loading ahead nearby with the author's phone off, and the Wi-Fi return over the internet with the author on mobile data; both phones on Wi-Fi over the internet and real phones were not checked for this version.
- **Pathweft Mini `0.1.0` (demo app, [app file on GitHub](https://github.com/amanverasia/pathweft/releases/tag/mini-0.1.0)):** a small separate app that shows other apps running on the network: chess, drawing together, a quiz and small pages between phones near each other. It has no internet permission and needs Pathweft 0.3.38 or later. [How to use and build it](docs/mini-demo.md).
- **Android `0.3.38` (test version: by invitation on Google Play, or as an [app file on GitHub](https://github.com/amanverasia/pathweft/releases); needs no Google Play Services; [getting started](docs/getting-started.md)):**
  - Publishing for contacts and visiting: publish a page for all your contacts from Settings → Pages → Make a page, then Publish, or with Also publish for all my contacts in the editor, or from the three dots on your own page. Every contact can open it from your name on the person's screen under Pages. Stop publishing, New version and Take down work as before, and Your pages in Settings → Pages shows what is published (at most 8). Contacts' phones load pages ahead when they are near each other or both on Wi-Fi, never over mobile data, so a page opens even while the author's phone is off. Both people need 0.3.38. Visiting, and loading ahead near each other, were checked on virtual phones only; loading ahead over the internet is covered by code tests only so far. The privacy page now describes contacts' pages and loading ahead and is dated 2 January 2027; the terms and Terms version 6 are unchanged, so nobody is asked to agree again.
- **Android `0.3.37` (test version: by invitation on Google Play, or as an [app file on GitHub](https://github.com/amanverasia/pathweft/releases); needs no Google Play Services; [getting started](docs/getting-started.md)):**
  - Pages: you can make a small website without scripts, or choose an HTML file, and send it to a person or a group, nearby and between contacts over the internet (measured on virtual phones only). Both people need 0.3.37. A page opens in Pathweft without internet in a locked viewer: scripts do not run, nothing leaves the phone, and a web link is asked about first. You can pass a page on, send a new version, take it down, report a page and block its author; under your own page you see whether it was delivered. The largest page is 64 KB, and **Settings → Pages** shows the space used, **Delete all pages** and blocked page authors. In a chat the **+** button beside the message field now offers **Photo** and **Page**.
  - The privacy page and terms now describe pages and are dated 4 January 2027; everyone is asked once more to agree (Terms version 6). Chats and contacts stay after the update. The invite-import help no longer names an old invitation rule that was removed.
- **Android `0.3.36` (test version: by invitation on Google Play, or as an [app file on GitHub](https://github.com/amanverasia/pathweft/releases); needs no Google Play Services; [getting started](docs/getting-started.md)):**
  - Group invitations between phones near each other are ready in about a second in our virtual-phone tests; before, they could take half a minute or stay in "collecting". Both people need 0.3.36. An open invitation window shows **Join** by itself when the invitation is complete, and old declined invitations no longer slow down or block a new one.
  - The invitation window is in plain words: who invites you, to which group, who is in it, and **Join** or **Decline**. Technical lines are behind **Details**. Invitations to a group of another app on Pathweft give a notification and a row in Chats naming the inviter and the app.
  - Terms and privacy are unchanged since 0.3.35 (Terms version 5), so you are not asked to agree again.
- **Android `0.3.35` (test version: by invitation on Google Play, or as an [app file on GitHub](https://github.com/amanverasia/pathweft/releases); needs no Google Play Services; [getting started](docs/getting-started.md)):**
  - After you add your first contact, or once after the update if you already have a contact, Android asks once whether Pathweft may always run in the background, so that messages are not delayed. **Allow** helps messages arrive sooner while the phone rests; **No** is fine, and it can be changed in Settings. Deny is never asked again. Chats and contacts stay after the update.
  - A phone that returns to the same Wi-Fi is found again within seconds, and messages that waited are sent when the link is back. Both phones need 0.3.34 for the fast return.
  - When phones can reach each other directly while a route goes through other people, they switch back from the route through others to the direct connection by themselves.
  - A photo can carry a caption under it (up to 500 characters): it is sent inside the encrypted photo, shown under the photo on both phones, in the chat list and in notifications, and copied by holding the photo. Both phones need 0.3.34 for captions.
  - The app's Arm engine file is smaller, so the download and update are smaller.
  - Photos over the internet: with Internet on, a photo to a contact who is not near goes through our encrypted photo store. An encrypted copy waits for up to 7 days and is deleted when their phone collects it; in a group, one copy waits for each member who is not near. We cannot open it. Both phones need 0.3.33 or later for photos over the internet. With Internet off, or while roaming, a photo waits until you are near; voice messages stay nearby only.
  - The privacy policy now describes the background question and its date is 1 January 2027; the terms are unchanged since 0.3.33 (Terms version 5), so you are not asked to agree again.
  - The photo editor adds arrows, circles and boxes, straighten from -45° to +45°, and mirror. Before sending, a photo opens full screen with Crop (free or square), Rotate, Draw, Text, Hide and Undo. **Hide covers it for good**: the black part is in the photo that is sent.
  - Group photo details show a saved name, or the same short form as the chat title when a member has no saved name. Chats and contacts stay after the update.
  - Names are saved on both phones when you add someone by code or link, and shown in the chat title, Chats and Network; a name you typed yourself is not overwritten. A photo as the first message makes a chat with the name on both phones, a preview and an unread count. Network keeps one **Add a person** button, with the tabs **My code** and **Scan**; the camera is inside Scan, with Paste link or code below, and camera permission is asked only when you open Scan.
  - Photos in chats: pick a photo, it is shrunk and its location details are removed. Photos go between phones near each other, also through a phone in between, and over the internet through the encrypted store as above. Tap a photo to open it full screen, **Save to gallery**, **Delete** on this phone only, or **Delete all photos** in Settings.
  - Ask to chat in Nearby: ask the writer of a note to chat; if they say yes both phones get each other's contact card and can write, and either can say not now. The request lasts 6 hours and **Let people ask to chat** can be turned off in Nearby settings.
  - Adding people: **Add a person** shows your code under **My code**, and scanning on the **Scan** tab; **Share link** and **Paste link or code** are there too. Near each other, one scan and 6 digits connects both phones and sets up the internet path. Far apart, one tap each by link finishes the connection by itself, with an optional 30-digit safety code that can be marked checked on each phone.
  - The unread counter of a one-to-one chat goes past 64; opening a chat on its newest message marks the whole chat read. Direct Bluetooth connections stay direct more reliably.
  - 1:1 and private group chat (up to 25 members locally, up to 8 over the internet), offline unread counts, mute, tappable links, private notifications (with optional names and Reply), message retraction, and search in all chats on the phone.
  - In chats with one person: replies with a quote, six reactions, and longer messages (up to 4,000 bytes, sent in parts).
  - Nearby: a public channel for short notes to the people around you, over Bluetooth and local Wi-Fi only, never over the internet. Anyone nearby can read the notes; phones drop them after 6 hours. On by default, and can be turned off.
  - Protected Links v1 (scrambled radio and LAN links), automatic path finding and experimental Double Ratchet forward secrecy, always on in the Android app.
  - Phone-to-phone Bluetooth LE with automatic scanning, dialling, and silent-link recovery; automatic Wi-Fi LAN discovery and router-free Direct Wi-Fi (Wi-Fi Aware and Wi-Fi Direct on Android 13+, without Location permission).
  - Node Map, offline relay mailboxes and invites, and the app-access approval interface (up to 32 contacts per grant, plus Groups permission).
  - Internet over Nostr relays (on by default in the Android app once the terms are agreed, and can be turned off; automatically pairs nearby contacts who both have it on, and supports custom/self-hosted relays).
  - Direct-connection (iroh) tests (on by default in the Android app, and can be turned off; they carry test data only, and real chats keep the existing route while mobile-to-mobile connection rates are measured).
  - Diagnostics for the test (required in test versions, after agreeing on the first screen; encrypted to the project; never message text, names, keys or location; removed before the public beta).
- **Desktop and multi-machine:** `A ↔ B ↔ C` LAN relay works on macOS and Linux; Bluetooth LE relay works across Mac, Linux, and Android.
- **Security and limits:** Pathweft uses established cryptographic primitives (`X25519`, `Ed25519`, `XSalsa20-Poly1305`, HKDF/HMAC-SHA256 via libsodium, plus NIP-44 v2 for the optional internet carrier). It has had informal reviews and parser fuzzing, **not** a formal independent cryptographic audit yet. Do not rely on Pathweft for sensitive or emergency messages. No iOS, LoRa, or full battery/range campaign yet.

## Where Pathweft is heading

*Planned direction — not yet built in `0.3.39`.*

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
