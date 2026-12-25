# Relays, storage and packet lifetime — design decisions

These are the owner's design decisions for relays, offline storage and how long a message lives (started 18 November 2026). A designated relay holds sealed copies for an offline recipient, who collects them automatically.

Status, 22 November 2026: implemented in the [relay mailbox](relay-mailbox-spec.md) and its [invite codes](mailbox-invites-spec.md), with an Android client. It has been verified on desktop and the Pi, on the Pixel 9a and Moto g52 over the LAN, and in a two-hop Bluetooth run through the Moto (22 Nov). GPS and area limits remain a separate discussion. Open work is in [PENDING.md](../PENDING.md). Background: [Meshtastic and MeshCore research](research/research-mesh-roles.md).

## Decided

1. **Passing on versus storing.**
   - **Passing packets on in real time** stays on by default for every device, with an off switch (the existing relaying decision), except in the Android app, which always passes packets on (D-108). This keeps phone-to-phone chains working with no infrastructure.
   - **Storing packets for later delivery** is done **only by relays**. Personal devices never hold other people's packets; they only keep their own outbox.
2. **Device roles.** The owner chooses a device's role.

   | Role | Examples | Passes packets on now | Stores packets for others | Visible |
   |---|---|---|---|---|
   | **Personal device** (default for phones and laptops) | phones, laptops | Yes, by default (off switch) | No, only its own outbox | Anonymous |
   | **Relay** (explicit choice) | Pi, rooftop box, router; later ESP32 boards | Yes | Yes: sealed packets only, within limits | Public, so it can be found |
   | *Later:* **Service** | a channel's home (like a MeshCore room server) | Yes | Its own channel's history | Public |
   | *Later:* **Sensor** | battery sensors | No (saves battery) | No | Owner's choice |

   A relay is expected to be plugged in and always on, and the app says so. Relays only ever hold sealed packets, so storage reveals no content. Too many relays on one shared radio cause collisions (Meshtastic's experience), so relay placement guidance and limits matter.

3. **Packet lifetime (decided 18 November 2026).**
   - **Apps choose** each message's lifetime. Pathweft is the base layer, and apps know how fast their messages go stale.
   - **Network protection** is set by Pathweft: a hard maximum of **7 days**. Relay owners can set a shorter maximum and per-neighbour storage limits on their own relays. Stored packets are sealed and anonymous, so limits cannot be per sender; proof-of-work stamps (as in LXMF) are the candidate for limiting anonymous senders.
   - **Default:** when an app does not say, the lifetime is **24 hours**.
   - Lifetime is measured as an **age budget**. Each relay subtracts how long it held the packet, using its own internal timer, so no shared clock is needed (devices like the Pi Zero have no battery-backed clock).
   - **Restarts:** stored packets survive a relay restart, but the relay's internal timer does not. A relay that restarts without a trusted clock assumes the worst: it deducts its own maximum holding time from each stored packet, so nothing can outlive its limits. With a trusted clock it deducts the actual downtime.

## Basic forwarding and waiting limits (decided 18 November 2026)

The first version will enforce the remaining hop count and local storage limits. Defer the hash-chain design. The initial hop ceilings are recorded below.

A **hop** is one handoff between devices. With three hops left, an honest device uses one to hand the packet to the next device, which sees two left. At zero, the destination can still accept the packet, but a relay stops passing it on.

The **waiting allowance** counts time spent in relay storage. If a message starts with 24 hours and a relay holds it for two hours, the next relay gets 22 hours. A relay can apply a shorter local holding limit. The allowance is a count of recorded waiting time, so an unreliable relay can underreport the time it held a packet. It cannot serve as a verified wall-clock deadline from the moment the message was sent.

## Open proposal: protecting the remaining allowance

A hash chain is one candidate. With a fixed checkpoint that the verifier can authenticate for that packet, a relay can compute the next value to spend one step. Computing an earlier value from the current one is infeasible. A relay can still pass on a value without advancing it or replay an earlier valid copy it already has. Relay-local limits and duplicate filtering are separate protections.

A stronger design needs to show how relays verify a checkpoint on sealed private packets without exposing the sender, how it handles replay, and what it costs on narrow links. The hash chain and its scope across private packets and announcements remain open. Today Pathweft's `remaining_hops` and the route request's hop and cost fields are unauthenticated.

Reticulum and LXMF are design references. In particular, storing encrypted messages on dedicated nodes and pacing announcements are ideas Pathweft can adapt to its own protocol. See [Reticulum research](research/research-reticulum.md).

## Deleting delivered copies (decided 18 November 2026)

Each relay deletes its own stored copy after it verifies confirmation that the intended recipient saved the message. If confirmation never reaches it, the copy expires under the agreed waiting limits. A connection succeeding or another relay accepting a copy is insufficient. The first version uses local deletion and expiry for other copies.

### Candidate confirmation mechanism (superseded)

This was the candidate considered on 18 Nov. It was superseded by the implemented authenticated acknowledgement, in which the recipient proves its mailbox credential and names the exact served copy ([relay mailbox specification](relay-mailbox-spec.md#deposit-pickup-and-confirmation)). The original idea is kept for the record. It was:

One candidate was a fresh random deletion token for each stored copy. The relay keeps a hash of the token alongside the sealed packet. The sender puts the token inside the encrypted delivery data, which the recipient can open. After saving the message, the recipient returns the token to the holding relay through a protected return path. The relay checks it against the stored hash and deletes that copy. This lets the relay identify its own copy without learning the message contents or the endpoint identities from the confirmation. The token authorizes deletion. The receiving software is responsible for releasing it only after saving the message.

Coordinating deletion across relays adds traffic and makes copies easier to correlate, so it remains a separate design question. **Confirmed 1 December 2026 (owner, D-11 K5):** keep deletion on confirmation rather than Knit's uniform expiry. The relay already sees pickups, so uniform expiry would hide little, and freeing delivered copies is what the D-9 limit fix relies on.

## Starting hop limits (decided 18 November 2026)

- **Private messages.** Start with up to eight handoffs on a single route. Apps can ask for a shorter reach. Eight matches the current discovered-path bound and the default of the manually routed envelope. The existing manual packet validator accepts up to 16 for that experimental format.
- **Announcements.** Start with up to three handoffs from the publisher. Channel administrators can choose a shorter reach. An announcement can branch out through many neighbours at each handoff, so give it a smaller limit and enforce traffic limits separately.

These are ceilings for the first version of this design. The announcement value is a starting point for testing. Hop counts limit device-to-device handoffs. A hop over a fast network or a long-range radio can cover a different distance from a Bluetooth hop. Geographic reach remains a separate design question.

## Pickup for offline messages (decided 18 November 2026)

For the first version, a recipient chooses one pickup relay and shares that choice privately with the contacts who can leave them messages. When a contact cannot reach the recipient, they can leave a sealed copy at that relay. When Pathweft on the recipient's device can reach the relay, it asks for waiting copies. After saving a message, it returns confirmation to the same relay in the pickup exchange.

This gives both parties a known place to go without querying every relay. It works while both can reach the chosen relay within the message's lifetime. A relay still observes pickup timing and the copies it serves. Design the private lookup and confirmation together so the request does not need to expose a public personal ID. Several relays and automatic choice were decided on 1 December 2026 (D-9, below): one chosen relay for now; later a backup only among relays whose key the person saved.

## Mailbox access (decided 18 November 2026)

Use a separate opaque deposit label for each contact at the same pickup relay. Pathweft shares that label privately with the contact. The relay uses it to sort sealed copies without needing a name or a permanent personal node ID. A contact who knows their label can submit messages under that label. Pickup requires a separate credential that the recipient keeps. Deletion after saving still requires the confirmation for the specific stored copy.

Separate labels give the recipient control over which contacts can get new deposit information and avoid showing the relay a single shared label for all contacts. The relay can still link deposits under the same label and may associate labels based on how and when they are collected. Using one label per contact adds lookup work. The credential format and revocation are implemented (see below and the [relay mailbox specification](relay-mailbox-spec.md)); rotation was decided on 1 December 2026 (D-9, below). Batching and traffic limits of pickup are implementation choices (Automatic pickup, below). The relay already links a mailbox's labels, because they are registered under one account.

## Behavior when storage fills (decided 18 November 2026)

Apply both a limit per deposit label and a limit for the whole relay. Remove expired copies before checking whether a new deposit fits. If either limit is still full, tell the sender that the relay cannot accept the deposit and keep the copies it already accepted. The sender keeps the message in its outbox and can retry later, including direct delivery if a path becomes available, within the original lifetime. A relay accepting a deposit only confirms storage at the relay. Delivery still requires confirmation that the recipient saved the message.

Limits per label divide space among mailboxes without treating a label as proof of a person's identity. The relay-wide limit bounds total storage. Until 1 December 2026 one mailbox, or a few busy contacts, could fill the whole relay; fixed then (D-9 and E-20, below).

## Automatic pickup (decided 18 November 2026)

While the recipient's Pathweft service is running, check the chosen relay when the service first has a path to it and when that path returns. If the path stays up, check again at a limited rate so messages deposited during a long connection are collected. Space out retries when the relay fails to respond or reports overload. Use one scheduler for that relay, with bounded work across contact labels. The app can present messages once Pathweft saves them locally.

Connectivity events can repeat rapidly, so the same pacing limits apply to them. Exact intervals and batch sizes are implementation choices to test, especially for slow radios and phones on battery. The protocol still needs a private lookup, a way to prove pickup authority and confirmation for each saved copy.

## Setting up a mailbox (decided 19 November 2026)

Order of work: (1) the relay owner registers a mailbox by hand, as in the prototype; (2) next, one-time invite codes made by the relay owner and redeemed in the recipient's app, so the owner does not type on the relay; (3) open sign-up on public relays later, limited by proof-of-work stamps, after the moderation and abuse discussion.

**Invite-code design (decided 21 November 2026):** one invite code grants one whole mailbox account (`pickup_key`), letting the recipient's app automatically add or remove per-contact deposit labels up to a cap (default 16). Unused codes default to a 7-day expiry, expire on clockless reboots (matching stored-copy restart safety), and support an explicit no-expiry option; raw invite secrets are never stored on the relay (only a salted SHA-256 hash), travel encrypted only after verifying the pinned relay's challenge, and can be revoked along with redeemed accounts by the relay owner. See [mailbox invite-code specification](mailbox-invites-spec.md) (implemented in the node, CLI and Android app; verified 22 November 2026).

**Lost phones, idle mailboxes and open sign-up (decided 1 December 2026, D-10):**
- **Lost phone:** no recovery in version 1. Mailbox copies are sealed to the recipient's main identity, so moving only the mailbox account would recover nothing. A new phone gets a new identity and a new mailbox (a new invite), and contacts re-add it, as decided on 23 November 2026. A paper recovery code was rejected: whoever steals it becomes the person.
- **New phone with the old one in hand:** a deliberate in-person move comes later (PENDING E-21). The old phone sends the identity, contacts and mailbox account directly to the new phone, encrypted, with both screens confirming, and then deletes its own copy. Conversation keys are moved, never copied, so it waits for forward secrecy to settle.
- **Idle mailboxes:** by default a mailbox with no pickup for 90 days is removed, with its labels and copies. The relay owner can change the period or turn it off, and the account list shows each mailbox's last use. A relay without a trusted clock counts idle time only while running. After each relay start nothing is removed for 7 days of running time, so clients can check in after the relay was off (owner decision D-14, 4 December 2026). Built 3 December 2026 (E-22): see [idle mailboxes](mailbox-invites-spec.md#idle-mailboxes-e-22-3-december-2026).
- **Open sign-up** with proof-of-work stamps stays parked until public relays (E-18) and an abuse discussion; invite codes remain the only way in.

## Relay limits, labels and relay choice (decided 1 December 2026, D-9)

- **Limits (Q1).** Until 1 December 2026 a relay kept at most 128 records in all, 32 per label and 8 waiting per label, and a delivered copy's record kept counting until the sender's lifetime ended (up to 7 days), so a late repeat was recognised. There was no limit per mailbox. As a result, 32 delivered messages used up a contact's label, four busy labels filled the relay for every mailbox, and one mailbox's 16 labels could take all 128 waiting places. Decided: delivered copies stop counting against the deposit limits (only a small marker is kept to catch late repeats), and each mailbox may use at most a quarter of the relay's waiting places. Built on 1 December 2026 (E-20): at most 32 waiting copies per mailbox, and markers bounded separately (32 per label, 1024 per relay). Tested on the M1 and Linux, and on the Pi Zero W on 3 December. The owner confirmed the numbers on 3 December 2026 ([relay mailbox](relay-mailbox-spec.md)).
- **Labels (Q2).** No automatic rotation. A contact's label is replaced only when the person cuts that contact off (for example by blocking, E-14). Since 4 December 2026 the node removes the label itself when the person blocks the contact, on desktop and Android alike. It keeps a private list of which label it gave which contact (M1) and retries a failed removal in the background until the relay confirms. A removed label is never reused. See [relay mailbox storage](relay-mailbox-spec.md#where-the-node-keeps-its-mailbox-labels-m1-and-the-contacts-mailboxes-m2). Rotating on a timer would hide nothing from the relay, which already links a mailbox's labels, and each new label must reach the contact privately, so mail could be lost while they are offline.
- **Relay choice (Q3).** One chosen pickup relay for now. Later, a second, backup relay, but only one whose key the person saved ([discovery](discovery.md) decision 9). Pathweft never chooses a stranger's relay on its own to hold someone's mail, because that relay would hold the copies and see pickup times. Automatic choice among saved relays can come with the public relay work (E-18).
- **"Groups-only relay setting" dropped (Q4).** The phrase in [PROJECT_PLAN](../PROJECT_PLAN.md) since the first commit was never defined. Storing is already limited by invite codes, and filtering passed-on traffic by group would reveal who is talking on discovered paths.
- **Not decided here:** pickup intervals, batch sizes and backoff are implementation choices (Automatic pickup, above); battery and bandwidth numbers for relaying phones come from measurements (H-6); moving a mailbox key and lost-key recovery were decided under D-10 (above).

## Geographic reach (pinned 19 November 2026)

Parked for later by the owner. Leading idea: a base-layer "short-range links only" packet flag, with declared areas enforced by fixed relays for announcement channels later, and phone GPS always optional and never sent to relays. This is not scheduled; it is listed under later stages in [PENDING.md](../PENDING.md).

## Implementation status

The mailbox deposits while the recipient is offline, retains the sealed copy across a relay restart and collects it automatically, including over discovered routes with separate transit nodes on each leg. It passes on macOS, Linux and the Pi Zero W (loopback), on the Android emulator, on a Pixel 9a and a Moto g52 over Wi-Fi LAN, and in a two-hop Bluetooth run through the Moto (22 Nov 2026). Remaining items are in [PENDING.md](../PENDING.md). [Relay mailbox specification](relay-mailbox-spec.md)
