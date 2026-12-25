# Desktop prototype

This page describes the desktop `pathweft` node: how to run the three-node proof, start a node by hand, and what its config fields mean. Status at 22 November 2026: the node runs on macOS and Linux (including the Pi Zero W) and is the base for the LAN, Bluetooth and Android tests. Open work is in [PENDING.md](../PENDING.md). Related: [contacts](contacts.md), [discovery](discovery.md), [relay mailbox](relay-mailbox-spec.md) and [mailbox invites](mailbox-invites-spec.md), [protected links](protected-links-spec.md), [sessions and forward secrecy](sessions.md), [outbox](outbox.md), [feeds](feeds-spec.md).

The shared Rust library handles identities, protected messages, routing decisions, hop limits, and duplicate suppression. The desktop executable adds TCP connections and a private local control socket.

## One-command proof

From the repository root:

```sh
python3 scripts/demo.py
```

Install Rustup, Python 3, a C compiler, and Make first. The project selects Rust 1.100.0 with rustfmt and Clippy. macOS needs the command-line developer tools; Linux needs the corresponding C build tools. The first build can access the internet to fetch Cargo dependencies and libsodium sources. The compiled nodes perform no internet discovery or service calls in this demo.

The script creates three distinct identities and starts three separate Rust node processes. Each listens on a dynamically assigned localhost TCP port, so the script does not reserve hard-coded ports. It configures A's and C's next hops through B, and B's next hops to the endpoints. There is no configured direct A–C route. This is a software topology: the operating system could connect the localhost listeners directly if instructed.

The checks demonstrate:

1. A sends text to C through B, including Unicode, quotes, and a newline.
2. C authenticates/decrypts it and sends an encrypted receipt back through B. A reports `delivered` only after accepting that receipt from C.
3. B's diagnostics show forwarding metadata without the private text.
4. Invalid ciphertext does not become an application message. Duplicate packets and oversized frames are rejected.
5. Stopping B prevents delivery through the configured route and removes B's local control socket.
6. With B's `relay` setting false, transit fails while B can still send its own message and receive its receipt. Omitting the setting leaves relaying enabled.
7. Identity files are private and creating an identity over an existing file fails.

Nodes and temporary state are removed on normal completion and handled exceptions. A force-killed demo process may leave state in its system temporary directory; avoid deleting paths belonging to other running nodes.

To reuse a built executable:

```sh
python3 scripts/demo.py --binary target/debug/pathweft
```

`cargo test --workspace --locked` runs this same process-level proof using Cargo's test binary, alongside the unit tests. Python is a development/test dependency; the Rust node does not invoke Python.

## Manual node

Build once, then create a persistent identity:

```sh
cargo build --locked -p pathweft
mkdir -m 700 .pathweft-state
target/debug/pathweft identity new --out .pathweft-state/a.key
```

The command prints the public identity (128 hex characters, two keys) and node ID as JSON. It never prints the seed. `identity show --identity .pathweft-state/a.key` displays those same public fields later. Keep the private file; deleting it changes the node's identity.

If an earlier single-key identity is in a state directory, the node refuses to start ("old single-key identity: create a new one with `pathweft identity new`") and its inbox, outbox, discovery counters, app registry and mailbox store refuse to open ("this file belongs to an older identity"). Nothing is cleared. `pathweft identity archive-old --dir .pathweft-state` moves the old identity files (`*.key`) and the files bound to them (`*.inbox.json`, `*.outbox.json`, `*.discovery.json`, `*.apps.json`, `*.mailbox.json`) into a new private `old-identity-<UTC date>` folder inside that directory, deletes nothing, leaves config files and feed stores alone, and refuses to run while a node holds the directory or when the directory already contains a current identity. Then run `identity new`, and re-add contacts from new cards. The state directory is ignored by Git.

Write `.pathweft-state/a.json`:

```json
{
  "name": "A",
  "identity": "a.key",
  "control_socket": "a.sock",
  "listen": "127.0.0.1:7401",
  "relay": true,
  "contacts": [],
  "routes": []
}
```

```sh
target/debug/pathweft node --config .pathweft-state/a.json
```

Run the node in its own terminal; use Ctrl-C to stop it. The node prints newline-separated JSON events. In another terminal:

```sh
target/debug/pathweft status --socket .pathweft-state/a.sock
```

The example starts a node without messaging contacts. Create separate identities/configs for additional nodes before sending. Each node needs a unique listener port and control socket. File paths in a config are resolved relative to that config's directory. The config decides whom the node trusts, so the node refuses to start if the config belongs to another user or others can change it (for example mode 0666), and says how to fix it. Group write (0664) is accepted only when the file's group is your own private group, the default on Debian-family Linux including the Pi; elsewhere, such as macOS, it is refused. Keep configs at mode 0600, ideally inside the private state directory: a config others can read reveals your contacts and relays.

**Backups.** On macOS, every private state directory Pathweft creates or opens is excluded from Time Machine (the same sticky exclusion as `tmutil addexclusion`; check with `tmutil isexcluded <dir>`). Backups therefore never hold your keys, session files or saved messages, and old session keys cannot outlive their deletion in a backup. Keep identity and mailbox key files inside the state directory so they are covered. On Linux and the Pi there is no standard backup tool to tell: exclude the state directory in your backup tool yourself. Moving an identity to another machine is a deliberate step, not something a backup does for you (decided 23 November 2026).

| Config field | Meaning |
|---|---|
| `name` | Diagnostic label: 1–32 ASCII letters, digits, underscores, or hyphens. |
| `identity` | Private identity file; regular file with no group/world permissions. |
| `control_socket` | Local Unix socket in a real private directory (normally mode 0700); a private OS lock excludes a second instance, and a refused stale socket can be reclaimed after a crash. Ordinary files and live sockets are preserved. |
| `listen` | TCP listener address; defaults to `127.0.0.1:0`, where zero chooses an available port. |
| `relay` | Forward traffic for others; defaults to true. Set false and restart to opt out. |
| `contacts` | Array of endpoint public identities, each a 128-character hex string (two keys). An old 64-character key is rejected with "public keys are now 128 hex characters (two keys); re-add this contact from a new card". Exchange/verify these through a trusted channel. |
| `routes` | Array of objects with `destination` (node ID) and `via` (next-hop IP address and nonzero port). |
| `links` | Optional discovery links: objects with `address`, `kind` (`lan`, `ble` or `other`) and optional `expected_peer` public identity. A non-empty list turns [discovery](discovery.md) on. |
| `discovery` | Turn discovery on even with no static links; links then arrive at run time. Defaults to false. With it (and Protected Links), `pathweft lan on --socket S --interface 192.168.1.20/24` makes the node find the Pathweft devices on that Wi-Fi or Ethernet network by itself; the node must listen there (`"listen": "0.0.0.0:0"`), and `pathweft lan off --socket S` stops it ([E-18](discovery-spec.md#neighbours-on-the-local-network-e-18-step-1-17-december-2026)). Name a home or office network only, never a VPN. |
| `powered` | Whether this node is on mains power (a path-cost hint for discovery); defaults to true. |
| `mailbox` | Optional. Turns on offline storage (a [relay mailbox](relay-mailbox-spec.md)) on a loopback prototype relay. Off unless configured. |
| `pickup` | Optional. Checks one pinned relay automatically, using a separate private mailbox identity. Off unless configured. |
| `mailbox_route`, `mailbox_route_contacts` | Optional. Where deposits for offline contacts go, and which contacts use that route. See the [mailbox specification](relay-mailbox-spec.md). |
| `feeds` | Optional. Announcement feed storage and exchange ([feeds](feeds-spec.md)). Off unless configured. |
| `forward_secrecy` | Experimental until an outside review (S-5). **On when the field is absent (E-42, 14 December 2026)**; set `false` to turn it off. A written config always names it, so a saved `false` is kept. When true the node uses one-time hello keys and per-message ratchet sessions with contacts that also support them, with per-contact state stored next to the control socket. See [sessions](sessions.md). A node with it off still receives and acknowledges a Hello without storing it. Passed M1 ↔ workstation over the LAN on 22 November 2026. |
| `strict_contacts` | Optional list of contact node IDs for which strict restart approval is required from startup (fail-closed), added to the node's durable list. |
| `protected_links` | **On when the field is absent (E-41, 14 December 2026)**; set `false` for the old plain links (no automatic fallback). A written config always names it, so a saved `false` is kept. When true, all inbound and outbound links use [Protected Links v1](protected-links-spec.md) and unprotected peers are refused. |
| `public_relay` | Default false. Proves this node's Identity v2 key during link handshakes (explicit infrastructure relay mode). **Only on a dedicated relay node** (owner decision D-8, 1 Dec 2026, enforced since E-19, 4 Dec 2026): the key it proves is the node's contact identity, so a personal laptop would announce that identity to every neighbour. The rule: **a node with `public_relay` on may have no pinned contact, no app grant and no group state** (group files, saved group key decisions, group reservation marks and saved group receipts). See [Public relay rule](#public-relay-rule). |
| `adapter_socket` | Optional private (mode 0600) Unix socket where local raw-pipe Bluetooth adapters attach when `protected_links` is true. |

For A to send to C through B, pin C's public key in A and A's public key in C. Set A's route to C via B, B's routes to A and C via their respective listeners, and C's route to A via B for receipts. B needs no endpoint contact keys just to forward. The demo pins all three public identities for convenience.

For text that should wait across restarts, use the separate [`queue` and `outbox` commands](outbox.md). Queuing confirms durable local storage; only an authenticated receipt marks delivery. After uncertain transmission, the outbox first attempts a receipt query and then redelivers the unchanged encrypted original in a fresh outer envelope. The recipient's durable inbox prevents a second text event. `cargo test` also runs a process-level outbox/SIGKILL recovery proof.

You can add/replace a route in a running node:

```sh
target/debug/pathweft route --socket .pathweft-state/a.sock --to NODE_ID --via 127.0.0.1:7402
target/debug/pathweft send --socket .pathweft-state/a.sock --to NODE_ID --message 'Hello through B'
```

Replace `NODE_ID` with the intended recipient's 64-character node ID. Text given with `--message` is visible to other users of the computer in the process list while the command runs, and stays in shell history. `--message -` reads it from standard input instead (for example `pathweft send … --message - < note.txt`); the same works for `queue`, `mailbox queue` and `app send`.

The CLI talks only to a real node socket: one owned by you, in a folder only you can open (where a node always puts its sockets). It refuses anything else, such as a socket in `/tmp`, before sending a message or invite card (CLI review C-2, 23 Nov 2026). A public key and a node ID are different values; `identity show` gives both. Runtime route changes are in-memory only. Configured contacts and the relay setting require restart.

Sending waits up to the receipt timeout, normally 3000 ms; `--timeout-ms` accepts 100–10000. A failure or timeout means **delivery was not confirmed**. A message may have arrived while its receipt was lost. Synchronous `send` has no background retry queue and does not redeliver after a successful connection/write; use `queue` for durable recovery. The separate inbox is durable, but neither path provides an exactly-once guarantee.

### Public relay rule

A public relay is a dedicated device, such as a Raspberry Pi or a rooftop box. It is never a personal laptop. The reason: with `public_relay` on, the node proves its own public key to every neighbour, and that key is also the node's contact identity. A person's laptop would announce who they are to everyone nearby. (A *pinned contact* is another person's public key that you saved so you can message them. An *app grant* is a request from a local app to use the node, whether you approved it or it still waits for approval. *Group state* is what the node keeps for the groups its owner belongs to: one file for each group, the owner's saved decisions about replacement keys, marks for groups being added, and the saved group receipts, which are a short list of recent replies to group messages.)

The node enforces this rule (E-19, owner decision of 4 December 2026):

- **At start it refuses** if `public_relay` is on and the node has any pinned contact (the `contacts` list), any app grant, approved or waiting, or any group state. The error gives counts only. It never lists contact names, node IDs, group IDs or keys:
  `public_relay is for dedicated relay devices only; this node has 1 pinned contact and 2 app grants. Remove them, or turn public_relay off, or run a separate relay node with its own identity`
  With group state the sentence lists every count, for example `this node has 0 pinned contacts, 0 app grants, 1 group file, 0 group key decisions, 0 group reservations and 0 group receipts`. A group file is counted by its name (64 lowercase hexadecimal digits and `.json`), so a damaged one counts too. A store or receipts file that cannot be read also stops the node, and is kept as it is. The saved app list is read even when you start without `--app-access`. Nothing is started and no control socket is left behind.
  A node that used to keep groups becomes a relay in two steps: run `pathweft group forget GROUP` for every group while `public_relay` is off, then turn it on and restart. Deleting the last group also deletes the saved group receipts. A relay itself never reads or writes the group files, the store or the receipts.
- **While it runs it refuses** every request that would make it personal, with the same first sentence and the action named, for example `public_relay is for dedicated relay devices only; this node cannot pin a contact while public_relay is on`:
  - `pathweft contact add` (the `add_contact` control request), which pins a contact;
  - `pathweft apps approve` (the `app_approve` request), which approves app access;
  - an app asking for access on the local app socket (`pathweft app request`), which would add a waiting grant;
  - every `pathweft group` command except `forget`, which would create or read group state. `group forget` only removes group state, so it is allowed; on a relay it answers `unknown group`.
- **Everything else keeps working:** relaying, discovery (`link_up`, `link_down`), status, listing apps, blocking, and hosting a mailbox for others (`register_mailbox`, mailbox invites). None of these pins a contact or gives an app access.
- **A fresh, empty node can be a public relay.** A personal node with `public_relay` off is unchanged.
- The setting is read when the node starts. It cannot be changed while the node runs, so there is no second check: to change it, edit the config and restart, and the start check applies.
- A laptop that should also relay runs a second, separate node with its own identity and `public_relay` on. Keep that node's contacts and app grants empty.
- Android has no `public_relay` setting. It always starts with it off, and a `public_relay` entry in its node settings is refused, so nothing changes there.

Tests: `crates/pathweft-node/src/node/tests/public_relay.rs` (node) and `crates/pathweft-cli/tests/public_relay_cli.rs` (CLI).

## Local interface and diagnostics

The CLI talks to the node over a permission-restricted Unix socket. Each request/reply uses the [same bounded frame format](protocol.md) as the TCP adapter, with a separate request schema:

```json
{"command":"status"}
```

The other requests are `{"command":"send","to":"NODE_ID","message":"hello","timeout_ms":3000}` and `{"command":"route","to":"NODE_ID","via":"127.0.0.1:7402"}`. Replies contain `ok` plus `result` or `error`. This is an experimental same-user desktop interface, not the final Android/third-party app API. Any process that can access this socket can send as the node and change its routes.

`status` exposes public identity, listener, relay setting, route/pending counts, forwarded/delivered counts, network rejection and duplicate counts, and accepted/ignored receipt counts. `forwarded` counts completed next-hop writes, not end-to-end delivery. A relay sees source/destination IDs and traffic timing. The receiving node's `text_received` event contains plaintext; treat endpoint logs accordingly.

## Validation record

On 16 November 2026, with Rust 1.100.0 on the M1 Mac, M4 Mac, and Linux Mint x86_64 workstation:

- The 6 core tests, 3 desktop unit tests, and 1 three-process integration test passed.
- The standalone demo command passed.
- Clippy with warnings denied and the formatting check passed.

The [physical three-machine LAN proof](lan-test.md) also passed with each computer acting as the relay, including a repeat with LAN SSH management. Later results: [Pixel and Android LAN tests](android.md), Bluetooth LE relays ([ble-link.md](ble-link.md)), and mixed phone/computer tests (see [CONTEXT.md](../CONTEXT.md)). The workspace test count changes often; run `cargo test --workspace --locked` for the current result. A router with its WAN physically unplugged and LoRa are not yet tested ([PENDING.md](../PENDING.md)). The desktop executable uses Unix APIs; Windows support has not been implemented. See [protocol limits](protocol.md).
