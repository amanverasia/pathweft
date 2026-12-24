<img src="assets/icon.svg" width="64" height="64" alt="">

# Pathweft

[Try the lake simulation](https://pathweft.com/) · [Website source](website/) · [Logos and branding](branding/)

Pathweft is a private chat app. Devices send each other encrypted messages directly, over Bluetooth LE, a shared Wi-Fi network or, on Android 13 and later, Wi-Fi without a router, and pass messages on for each other. Nearby, it needs no server, no account and no internet connection. For people far away, optional internet chat carries the same encrypted messages through free public relays. Relaying is on by default; the Android app always relays, and desktops and relay devices can turn it off. Other apps can use the network through an app interface.

The Android app is in Google Play internal testing. This is the source of Pathweft 0.3.19: the Android app (`com.pathweft.app`), the desktop node and command-line tool `pathweft` for macOS and Linux, their Bluetooth LE adapters, and the Rust libraries they share.

## Status

Pathweft is an early version.

- Messages are encrypted from device to device with standard methods from libsodium. Links between neighbours are encrypted too (Protected Links), and forward secrecy is on by default but experimental. The [documents](#documents) describe how.
- **No outside security review has taken place yet.** Do not use Pathweft for anything that would hurt you if someone read it or if it got lost.
- Android phones find each other and exchange one-to-one and group messages over Bluetooth, with no computer in between. This passed the automated checks on two and three virtual Android phones.
- Phones on the same Wi-Fi network find each other by themselves and prefer that link ([discovery](docs/discovery-spec.md)). This worked on three real phones in version 0.3.3.
- In 0.3.4: **Direct Wi-Fi** links phones over Wi-Fi Aware without a router, on Android 13 and later phones whose Wi-Fi supports it, with no Location permission ([design](docs/android-wifi-aware-design.md)). Android emulators have no Wi-Fi Aware, so two-phone Wi-Fi Aware has not been tested on real phones yet.
- In 0.3.5: **Wi-Fi Direct fallback and clearer Wi-Fi messages** — on Android 13 and later phones without Wi-Fi Aware, Direct Wi-Fi falls back to Wi-Fi Direct in periodic 30-second windows with Nearby devices permission only ([Wi-Fi Direct design](docs/android-wifi-direct-design.md)), and the Network Wi-Fi row reports active/unsupported states and suspected router client isolation more clearly.
- In 0.3.6: **Wi-Fi Aware ↔ Wi-Fi Direct radio-slot handoff** — on Android 13 and later phones with Wi-Fi Aware, Pathweft now pauses idle Wi-Fi Aware during Wi-Fi Direct windows and connections and resumes Wi-Fi Aware afterward, so Aware-capable phones can connect directly without a router to Android 13 and later phones that only support Wi-Fi Direct. Real-phone verification of both Wi-Fi Direct and two-phone Wi-Fi Aware is still pending.
- In 0.3.7: **Exact connection visibility** — each person in reach (and each network event) now shows the exact connection in use (**Same Wi-Fi**, **Wi-Fi Aware**, **Wi-Fi Direct**, or **Bluetooth**) on the Network screen, in 1-to-1 chat headers, on person pages, in group member lists, and in the raw network log.
- In 0.3.8: **Node Map** — "See the map" on the Network screen opens a radial map showing how your phone connects to contacts and nearby Pathweft devices over Same Wi-Fi, Wi-Fi Aware, Wi-Fi Direct, Bluetooth, or fixed routes, with tap-to-inspect cards and a collapsible tray for contacts out of reach (local-only view; no over-the-air protocol changes).
- In 0.3.9: **optional internet chat** — off until you turn it on. One-to-one messages to people far away go through free public relays, which can see your IP address, when you send or check for messages, how much data you exchange and the inbox keys you use, but cannot read what you write. Nearby paths are tried first.
- In 0.3.11: **chatting over the internet made simple, and a first-run guide** — a short guide on first launch shows how to add people, chat nearby and turn on internet chat. **Add a person → Invite someone** turns on internet chat in the same step and shares an invite as a normal message; the other person pastes the whole message under **Paste a card or invite**. In person, you still scan each other's QR code. People you connect with over the internet are saved as contacts, and groups move up in Chats when a message arrives.
- In 0.3.12: on a fresh install, **Add a person starts Pathweft when it is needed** — the guide's Add your first person, Invite someone and checking a pasted invite start it, after Android's permission questions, instead of asking you to turn Pathweft on first. Just opening Add a person leaves a network you turned off as it is.
- In 0.3.13: **returning to a group** — someone who left a group, or was removed, can be invited back and keeps their earlier messages; a person who was removed now hears when they are added again. After rejoining, the first message waits a moment while Pathweft checks with the others, then sends by itself. Message notifications have a **Mark as read** button.
- In 0.3.14: **groups over the internet** — in groups of up to 8 people, group messages, invitations and member changes also reach people far away, if you both use internet chat and are connected with an internet invite. Your phone sends a separate encrypted copy to each of them; a relay may guess that the copies belong to a group, but cannot see its name, members or messages. Everyone in the group needs 0.3.14. Internet messages arrive more reliably, and when a contact moves to other default relays, the app no longer asks you. This passed the automated checks and one test of three simulated phones over the public relays; it has not been tested on real phones yet.
- In 0.3.15: **simpler ways to add people** — **We're together** scans each other's codes, **We're far apart** sends an invite. When two contacts who both turned on internet chat are near each other, their phones exchange the details inside the encrypted chat, so one setup per person is enough. **Help test delivery**, off by default and only for the internal test, sends small test messages to other testers and encrypted results to the project; a build without the project's app key hides it.
- In 0.3.16: **invite links** — an invite can be sent as a pathweft.com link that opens in Pathweft; both people compare a safety code before connecting. The invite is in the part after “#”, which browsers do not send to the website. **Show names in notifications**, off by default, says who wrote, never what, and adds **Reply** to the notification. **Keep Pathweft running** in Settings shows whether Android limits the app.
- In 0.3.17: **mute a chat** — a muted chat gives no notification and keeps its unread count; nobody else is told. **Links in messages can be tapped**: Pathweft shows the full address and asks before your browser or another app opens it, and loads nothing by itself. Internet chat with a contact no longer stops working after a second invite is approved late, and after a reply on Android 14 the notification goes away (tried on virtual phones; Android 13 and older not tried).
- In 0.3.18: **a new map** — people near you below, people you reach by internet above, or the same as a list; a dot runs along a line only when the phone knows that a message took that way. For testers who turn on “Help test delivery”: **Send a test message now** shows for each person whether the test was sent, which way it went and when it arrived, and testers find each other reliably (tried on virtual phones; two real phones not tried yet).
- New in 0.3.19: the Android app **always passes messages on** for others (the switch is gone; desktops and relay devices keep it). Test results show the app version you are really on, and the real reason when a test message was not sent or did not arrive. One **My card** page shows your contact code.
- No LoRa, iOS, range or battery results yet.

## Run the local demos

Install Rustup, Python 3, a C compiler and Make. The repository pins Rust 1.100.0 in `rust-toolchain.toml`. The first build downloads the dependencies and builds libsodium. The demos build `pathweft` and start real node processes on this computer, with temporary identities.

```sh
python3 scripts/demo.py                       # three nodes relay encrypted text
python3 scripts/discovery_demo.py             # the same, with routes found by discovery
python3 scripts/mailbox_demo.py               # a relay keeps a message while the recipient is offline
python3 scripts/mailbox_demo.py --discovered  # the same over discovered paths, with five nodes
```

## Build and test

```sh
cargo build --locked -p pathweft
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all -- --check
```

[Desktop node](docs/desktop.md) explains how to run a node by hand and what each setting does. Fuzzing is in [fuzz/](fuzz/README.md). The `scripts/*_reference.py` files are independent Python implementations of parts of the protocol, written from the documents, for cross-checks.

For the Android app, install JDK 17, the Android SDK with platform 37 and NDK 28.2.13676358, and the Rust targets:

```sh
rustup target add aarch64-linux-android x86_64-linux-android
python3 scripts/build_android.py --sdk /path/to/android-sdk --abi arm64-v8a --abi x86_64
```

This builds the debug app `com.pathweft.app.debug` ("Pathweft test"), which can be installed next to the version from Google Play. The app does not need Google Play services. `--release` also builds the unsigned release APK and the bundle for Google Play; it needs Python 3.11 and `rustup component add rust-src`.

## Documents

How Pathweft works on the wire and on disk, and what it protects:

- [Protocol](docs/protocol.md): how messages are built, encrypted, framed and forwarded, with the size and resource limits.
- [Identities](docs/identity-v2-spec.md) and [contacts](docs/contacts.md): two-key identities, contact cards and the 30-digit verification code.
- [Protected Links](docs/protected-links-spec.md): encrypted links between neighbours.
- [Sessions](docs/sessions.md) and the [forward secrecy specification](docs/forward-secrecy-spec.md): the Double Ratchet inside Pathweft's envelope.
- [Discovery](docs/discovery.md) and its [specification](docs/discovery-spec.md): how devices find routes. [Direct Wi-Fi on Android (Wi-Fi Aware)](docs/android-wifi-aware-design.md) and [Wi-Fi Direct fallback](docs/android-wifi-direct-design.md): links over Wi-Fi without a router.
- [Outbox](docs/outbox.md) and [inbox](docs/inbox.md): saved messages, receipts and their recovery.
- [Relays and storage](docs/relays-and-storage.md), the [relay mailbox](docs/relay-mailbox-spec.md), [mailbox invites](docs/mailbox-invites-spec.md) and [contact mailbox updates](docs/contact-mailbox-spec.md): messages for someone who is away.
- [Groups](docs/groups.md): the [membership log](docs/groups-membership-spec.md), [group messages](docs/group-messages-spec.md), [group-only members and invitations](docs/groups-2c-design.md) and [membership in the desktop node](docs/groups-node.md).
- [Feeds](docs/feeds-spec.md): signed one-way announcement channels.
- [Internet chat](docs/internet-nostr-spec.md): how encrypted messages travel through public relays when people are far apart, and what the relays can see.
- [App interface](docs/app-interface.md) and [app protocol](docs/app-protocol.md): how other apps use Pathweft.
- [Compact binary encoding](docs/binary-encoding-spec.md): a decided design, not built yet.

Also: [Getting started on Android](docs/getting-started.md) and a [reading list for contributors](docs/reading-list.md).

## License

Pathweft's original code is under the [Apache License 2.0](LICENSE). The Android app also contains software and a font by others; their notices are in [licenses.txt](android/app/src/main/assets/licenses.txt), and the app shows them under **Open-source licences**. The licence of the Inter font used for the logo is in [branding/](branding/Inter-OFL.txt).

Questions and reports: support@pathweft.com.
