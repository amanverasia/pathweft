# Adding contacts: cards and verification codes

**What this is.** How two people add each other as contacts: a contact card (shown as a QR code or text) and a 30-digit verification code to compare outside Pathweft. Cards carry two keys (identity v2, [specification](identity-v2-spec.md)).

**Status, 22 Nov 2026.** Cards, codes, desktop terminal QR, Android show-QR, add by paste and add by camera scan are built and tested. The Pixel 9a's camera scanned the Moto g52's card on 22 Nov. Not covered: a scan on the Moto, scans of hostile cards on a phone, and any run with WAN unplugged ([PENDING](../PENDING.md)).

Owner decision (18 November 2026): people add each other mainly by **scanning a QR code in person**. When they cannot meet, they accept a key remotely and **compare a verification code** by voice or in person. Trust-on-first-contact may come later, only as an explicit opt-in. A pinned key is never replaced silently.

## Status

| Part | State |
|---|---|
| Card format and verification code (`pathweft-core`) | Done, with tests |
| Desktop CLI: show card as terminal QR, read a card, show the code | Done, with tests |
| Android: show own QR, add from a pasted card, show the code | Done; emulator-tested. A real card was scanned on the Pixel 9a on 22 Nov ([below](#physical-phone-scan-22-november-2026)); the paste path has no separate phone record |
| Scanning a QR with a camera (Android) | Built: **Add a person → Scan a QR code**. Decoder unit-tested and camera screen emulator-tested. One real end-to-end scan with a phone camera (Pixel 9a, 22 Nov) is done under identity v2 |
| Adding a contact to a running node without a restart | Done: `add_contact` request (desktop `pathweft contact add`, Android Add a person). Never replaces a key; your own key is refused |
| Personal blocking (node, desktop CLI, Android) | Built in the node, command-line tool and Android app (4 Dec 2026, E-14). Tested with Rust node, CLI and Android bridge tests plus Android JVM unit tests; Android emulator and phone UI runs not done yet |

## Contact card

What the QR code carries:

```
pathweft:contact/2/<128 lowercase hex public identity>/<4 hex checksum>[/<name>]
```

- The public identity is **two keys** (identity v2, [specification](identity-v2-spec.md)): the X25519 encryption key then the Ed25519 signing key, 64 bytes, written as 128 lowercase hex characters. A card is at most 224 characters (the longest valid card, with a 32-character name, is 185), checked before parsing; unknown versions, uppercase hex, extra fields and malformed names are rejected. A 185-character card still fits a normal QR code (tested: the terminal QR decodes back to the exact card with an independent decoder).
- Version 1 cards (`pathweft:contact/1/...`) are rejected with "version 1 cards are no longer accepted; ask the person for a new card". Old 64-hex keys are rejected with "public keys are now 128 hex characters (two keys); re-add this contact from a new card". A feed card never parses as a contact card, and the reverse.
- The checksum (first two bytes of a domain-separated SHA-256, `pathweft/contact-card/v2\0`, over all 64 key bytes and the name) only catches typing or scanning mistakes. It is not authentication: whoever makes a card can make a valid checksum.
- The name (1–32 ASCII letters, digits, `_` or `-`) is a label chosen by the card's owner. It is never used to identify anyone and is not stored in node configuration. If a card's name matches an existing contact but its key differs, treat it as a different person, never as an update.
- Scanning in person is what makes a card trustworthy: you know whose device you are looking at.

## Verification code

When people cannot meet, each side computes a 30-digit code from both public identities and they read it to each other. Both see the same code:

```
97905 54661 04733 67533 76027 88163
```

How it is built: each person's full 64-byte public identity (both keys) alone gives 15 digits (SHA-256 with domain string `pathweft/verification-code/v2\0`, 5200 rounds; three 5-byte chunks, each reduced to five digits). Because the whole identity is hashed, comparing the code verifies both keys at once. The two halves are shown in a fixed order (by identity). An attacker who swaps keys must find a key whose 15-digit half matches one specific person's half, about 2^50 key trials of 5200 hashes each, rather than any two matching values of a single combined hash, which a birthday search would find after only about 2^33 tries. This is the same shape as Signal's safety numbers.

Compare it in person or by phone call, never over Pathweft itself: if the keys were swapped, an attacker controls that channel too. A shorter code would need an interactive commit-then-reveal exchange; that is possible later work.

## Desktop commands

```sh
pathweft contact card  --identity a.key --name alice   # terminal QR + card text
pathweft contact card  --identity a.key --no-qr        # card text only
pathweft contact parse 'pathweft:contact/2/...'        # checks the card, prints id/public_key to pin
pathweft contact code  --identity a.key --peer 'pathweft:contact/2/...'   # or --peer <128-hex key>
```

After reading someone's card, pin it on a running node with `pathweft contact add --socket a.sock --peer '<card or key>'`. Like `route`, this is in memory only: also add its `public_key` to your node's `contacts` in the configuration file to keep it after a restart. (Android saves it in the app's settings automatically.) **Both people must add each other**: a node drops text from senders it has not pinned, so a one-way exchange lets messages through in one direction only.

## Android

Open **Add a person** from Network, Chats or Node Map. In person, take turns using **Show my card** and **Scan a QR code**. For someone far away, choose **Invite someone** and share privately. The recipient can use **Paste a card or invite** with the entire shared message and tap **Check**. Scan and paste both recognise contact cards and internet invites.

For an internet invite, Pathweft asks before turning on internet chat if it is off. Compare the code in the preview with the other person through a channel you trust before tapping **Connect**. They then review your request. To send your own invite, see [Add a person on Android](android.md#add-a-person).

**My card** (Network), **My contact card** (Settings) and **Show my card** (Add a person) open the same page; from the first two it is titled **My card**, from Add a person **We’re together**. It asks once which name to put on your card (you can leave it empty), then shows your QR code, the card text, **Copy card**, **Change name** and **Scan their code**. Turning the phone shows it again, and dialogs stay open. When you scan or paste someone else’s card, Pathweft shows the person's name and ID, the 30-digit verification code with advice to compare it outside Pathweft, and any warning:

- the key is already a contact (nothing to add);
- a contact with the same or a similar name but a different key exists: this is treated as a different person and the existing contact is never changed.

**Scan a QR code** asks for camera permission when you tap it and opens a full-screen camera. A scanned card goes through the same strict Rust check and the same verification screen as a pasted card. If camera access is refused, the app says pasting still works. Scanning uses Android's built-in Camera2 API and the ZXing core decoder (`com.google.zxing:core` 3.5.4, Apache-2.0, pure Java, no runtime dependencies, no Google Play Services). The manifest marks the camera as optional, so phones without one can still install the app.

**You decide what to call a contact.** The name on their card is filled in when you add them, and you can change it there or later with **Rename** in **Contacts**. The app refuses a name that another contact already has, and one that is easily mixed up with it, such as `A1ice` and `Alice`. So nobody can pass as a friend just by putting that friend's name on a card. It cannot catch every trick, and only the verification code proves whose card it is. Contacts without a name are shown by their short ID.

Names are stored separately from node settings (the app's `contacts` preferences), so saved node settings are unchanged. They are never sent to anyone. The app reminds you that the other person must add your card too. Cards and codes are produced by the same Rust code as the desktop, through the JNI bridge; they work while the network is stopped.

## Blocking contacts (E-14, 4 December 2026)

Blocking stops a contact's future messages from reaching any app on your device.

- **Internet chat.** Blocking also stops internet chat with that person. Pathweft stops listening on their private inbox, drops pending introductions and withdraws the local descriptor. Copies already sent to relays cannot be recalled. Unblocking allows a new invitation but does not reconnect the old chat. Deleting a contact also ends the connection and leaves any existing block in place.
- **Contacts connected over the internet.** On Android a connection is saved as a contact once it is active (owner, 20 Dec 2026, D-78). A pending, declined or unfinished invitation does not add a contact. Stopping internet chat or letting the connection expire keeps the saved contact for nearby chat; only deleting it removes it. A connection that could not be saved, for example because the contact list is full, is tried again at the next network start or settings change; until then it is only a live contact. The desktop node pins such a contact only while its connection is live.

- **One saved block list.** The node saves blocked **node IDs** (each contact's 64-character public identifier) in a private file beside its control socket (`<control socket>.blocks.json`). Only your user account can read or write that file (mode `0600`). Blocking survives restarts, and up to 256 contacts can be blocked. Your own node ID is refused.
- **Dropped before any app sees it.** When a blocked contact sends a message, the node stops treating them as a pinned contact for receiving. It drops plain texts and **app-channel** messages (messages tagged for a specific app). It also drops **forward-secret** messages (messages encrypted with one-time keys that rotate per message), **redeliveries** (queued retries sent again later), and **receipt queries** (checks asking whether an earlier message arrived). The node first checks that the message really comes from that contact (a forged sender is refused as for any stranger), then drops it before it is saved or reaches any app. The node sends no **receipt** (the automatic confirmation that a message arrived). The sender's device keeps retrying until the message expires.
- **Mailbox copies.** A **relay mailbox** holds encrypted copies for you while your phone is offline. Each contact sends copies to a private **deposit label** (a random unique identifier, called a UUID). When your node picks up a mailbox copy from a blocked contact, it drops the copy with no receipt. It then tells the relay to delete that copy so the node does not fetch it again.
- **Pre-block messages and unblocking.** Messages already in your inbox stay untouched when you block someone. Unblocking lets their future messages arrive again. Hiding a blocked member's messages inside a private group comes later with group messaging (E-7).
- **You cannot send to a blocked contact (4 Dec 2026).** While a contact is blocked, the node refuses every one-to-one send to them with the error "this contact is blocked; unblock them before sending". That covers your own `send`, `queue` and `queue_mailbox`, and an app's `send` and `queue`. Nothing is saved, and no forward-secrecy key advances (the session files stay exactly as they were). Unblocking allows sending again. An app is answered exactly as for a contact outside its grant ("recipient is outside the app grant"), so an app cannot tell that a contact is blocked; only your own commands say "blocked". That holds even when the block lands between the app's grant check and the save: the owner-only "blocked" refusal is turned into "recipient is outside the app grant" on the app's path. On Android the app's `contacts` list also leaves a blocked contact out of its grant, so the app sees the same list as for a contact it was never granted (if the block list cannot be read, `contacts` fails instead of listing everything). A blocked contact also gets no automatic mailbox drop-off. Nor does the node send them a **session acknowledgement** (a short automatic forward-secrecy reply), even one made due by a message that arrived just before the block (E-34, owner decision D-21); it is sent after an unblock. Likewise no **receipt** goes to a blocked contact, even for a message that arrived just before the block (E-35, 4 Dec 2026); their device keeps retrying, and the message is confirmed after an unblock.
- **Blocking cancels waiting messages (D-18, 4 Dec 2026).** Blocking cancels every message to that contact that is still waiting in the outbox (queued, in flight or unconfirmed), yours and apps', the way revoking an app cancels its entries. They finish as `cancelled`; an app's entries are removed 24 hours later. A message already being written may still arrive. Unblocking does not bring them back: send again if you still want to. The `contact_block` reply carries `cancelled_messages` and the event `contact_outbox_cancelled` reports the count. On Android a block made while the node was stopped cancels the waiting messages in the outbox file at that moment, so a later unblock before the next start cannot bring them back; the contact screen then shows the count. Nothing is written for a blocked contact after the block: the save of a queued send checks the block in the same step that writes the entry (so a block that lands while a send is being prepared wins), and the outbox worker cancels, instead of sending, any message to a blocked contact that it still finds. A deposit copy that is being sent to the mailbox when its entry is cancelled is checked once more right before the copy is written and is dropped if the entry is no longer waiting. **A known limit (D-20, 4 Dec 2026):** an app keeps seeing its own waiting messages to a contact who is then blocked, now with the state `cancelled`. The app learns only that its messages were cancelled, not why; it is never told that the contact is blocked, and it cannot tell that from a contact it was never granted.
- **Apps cannot see a blocked contact's messages (4 Dec 2026).** While a contact is blocked, a third-party app's `inbox` leaves out that contact's messages, and `inbox_read` answers "unknown message" for them, exactly as for an id that never existed. Your own inbox (the owner commands) is unchanged and still shows everything. Nothing is deleted: unblocking shows the messages to the app again. An app's `inbox_forget` on such a message also answers "unknown", so an app cannot delete what it cannot see.
- **The label is removed for you, on desktop and Android (4 Dec 2026).** Blocking also removes the **deposit label** you gave that contact on your own relay mailbox, so the relay stops holding copies from them. The node keeps a small private list of which label it issued to which contact (**mapping M1**) in its mailbox client file, `<control socket>.mailbox-client.json` (file version 2; version 1 files load unchanged, and a newer version is refused untouched). The label is never used again: a later unblock does not bring it back, and the contact needs a new one (**D-9**: a revoked label is never reused). If the relay does not answer, the node keeps the label on a short **pending removal** list (at most 64) and retries in the background, with growing waits, until the relay confirms. The `contact_block` reply says what happened: `mailbox_label` (the label), `mailbox_label_removed` (true when the relay confirmed at once) and `mailbox_label_pending` (true when it is queued for a retry). A block made while the node was stopped, or an older block whose label is still on the list, is repaired when the node starts. `mailbox_add_label` for a contact checks everything that could refuse the label (the contact already has one, or the label belongs to another contact) before the relay is asked. After the relay has issued the label, the block is checked again in the same step that saves the map: if the contact was blocked meanwhile, the label is saved and moved to the pending removals at once, the request fails with "blocked while their label was being issued", and the background worker removes the label at the relay.
- **Counters and events.** Each dropped message from the real contact raises the `blocked_dropped` counter in node `status`. It also emits a `blocked_text_dropped` event with a `source` field naming the sender.
- **Desktop commands.** Manage the block list on a running node using the **command-line tool (CLI)** and the node's **control socket** (the private file used to talk to the local node). Pass a 64-character node ID, a 128-character public key, or a contact card:

```sh
pathweft contact block   --socket a.sock --contact <node ID, key or card>
pathweft contact unblock --socket a.sock --contact <node ID, key or card>
pathweft contact blocks  --socket a.sock
```

These commands use the `contact_block`, `contact_unblock` and `contact_blocks` control requests. A node that joined a mailbox with `pathweft mailbox redeem` records the label of each contact for you: give the label to a contact with `pathweft mailbox label add --contact <node ID>` (it registers a new label on the relay and remembers it for that contact; a blocked contact, or one that already has a label, is refused). `pathweft mailbox label contacts` shows which label belongs to which contact and which removals are still waiting. Labels you added before this feature with plain `label add` (no `--contact`) belong to no contact, so blocking does not touch them; remove those with `pathweft mailbox label remove`. A node whose mailbox comes from the settings file (`pickup`) has no client file, so it keeps no label list; blocking works there for everything except label removal. See [relay mailbox storage](relay-mailbox-spec.md#where-the-node-keeps-its-mailbox-labels-m1-and-the-contacts-mailboxes-m2).

- **Android.** See [Android blocking](android.md#blocking-contacts-e-14-4-december-2026).

## Identity v2 update — 19 November 2026

Cards and codes moved to two-key identities ([specification](identity-v2-spec.md)). Rust core and CLI: the card and the code match values computed by an independent Python implementation (the key derivation reference is `scripts/identity_v2_reference.py`); tests cover the round trip, the longest card (185 characters), rejection of version 1 cards, 64-hex keys, uppercase hex, typos, changed or dropped names, extra fields, zero halves, a changed Ed25519 half only (the checksum covers all 64 bytes) and overlong input; the verification code changes when either half changes and differs from the old single-key code. Old saved contacts, cards and identity files stop working; nothing is converted or deleted. See [identity v2 state handling](identity-v2-spec.md#existing-state-on-devices-what-happens-to-old-files) and `pathweft identity archive-old --dir <state dir>`. The Android app and its scanner were updated afterwards (see [Android](android.md#identity-v2-on-android-19-november-2026)): software only when written; since then the Pixel 9a and the Moto g52 have run fresh v2 builds (22 Nov) and the Pixel scanned a v2 card (below).

## History: version 1 (single-key) cards, 18 November 2026

The first card and code were built and tested on 18 Nov with one key per identity; identity v2 superseded them (above). What carried over: the card parser rejects damaged or hostile input; the terminal QR decodes back to the exact card with an independent decoder (`rqrr`, test-only; whether a phone camera reads the terminal rendering was not tried then), the scanner decodes a Pathweft card from synthetic camera-like frames and ignores other QR codes, and a running node adds a contact live without restart, never replacing a key and refusing its own (`contacts_can_be_added_live_without_replacing_or_self_pinning`). New dependencies: `qrcode` 0.14.1 in the CLI and `rqrr` 0.11.0 for tests. The emulator run (UI suite 3/3 fresh installs, [screenshot](../work/android-contact-card-emulator.png), [report](../work/android-contacts-emulator.json)) and an emulator virtual-camera attempt that did not reach the QR ([screenshot](../work/android-scanner-emulator-camera.png)) were single-key results; the 22 Nov phone scan below is the real camera evidence.

## Physical phone scan (22 November 2026)

**What passed.** The Pixel 9a's camera scanned a QR code of the Moto g52's identity v2 contact card. The Pixel added the contact and the 30-digit verification codes matched ([report](../work/pixel-contact-qr-scan-2026-11-22.json); the code itself is left out here). Both phones held fresh v2 identities. The report does not record which screen showed the QR.

**Exchange afterwards (Wi-Fi LAN, not Bluetooth).** Pixel 9a → M1 relay → Moto g52 and back passed twice, and a direct Pixel ↔ Moto exchange passed twice. Each run checked exact text, authenticated receipts and, for the relay runs, no plaintext in the relay log; stopping the relay and turning its relay switch off blocked delivery. Send-plus-receipt took about 1.5–3 s including adb overhead. The test driver set up its own routes; the report does not say the exchange used the contact entry made by the scan.

**Disclosed failure.** A first direct attempt failed ("next hop unavailable") while a ping between the phones also failed. Pings and TCP connections worked a minute later and in both directions afterwards, so the report treats it as a transient ARP or Wi-Fi power-save miss. It is not a finding of router client isolation.

**Not covered:** a camera scan on the Moto g52, scanning with a desktop terminal QR, scans of invalid or hostile cards on a phone, and any run with WAN unplugged (tracked in [PENDING](../PENDING.md)). The desktop card and code checks across the M1, the workstation and the Pi (21 Nov) pasted cards between hosts; the live add and message exchange in that run happened within one host, not across hosts ([report](../work/evening1-contacts-2026-11-21.json)).


### Learned mailbox targets

A pinned contact can send a signed mailbox target or withdraw it. The node keeps the contact's latest accepted update number through manual overrides and blocking. Blocking stops advertisements, confirmations and automatic drop-off for that contact. After unblocking, a contact can retry a refused update. [Contact mailbox updates](contact-mailbox-spec.md)
