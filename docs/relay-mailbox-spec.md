# Relay mailbox prototype

Alice sends, a designated relay stores, and Bob collects automatically when his node is running. This page is the reference for how the mailbox works and how to set one up by hand. The mailbox supports direct connections and paths discovered over configured neighbour links, over plain TCP, protected links and Bluetooth.

Status, 22 November 2026: implemented and tested on desktop and Pi (the Pi Zero W ran the three-process test, 21 Nov), with an Android client, phones (Pixel 9a and Moto g52) and a two-hop Bluetooth run through the Moto (22 Nov); see [hardware results](#hardware-results-2122-november-2026). Open items are in [PENDING.md](../PENDING.md).

Since 21 to 22 November the easier way to set up a mailbox is [invite codes](mailbox-invites-spec.md): the relay owner creates a one-time invite, the friend redeems it in the app and registers their key and per-contact labels automatically. The manual steps below remain the low-level path.

## Run the prototype

Run `python3 scripts/mailbox_demo.py` from the repository root for a local proof. It uses isolated state directories and simulates lost replies between the processes. Run `python3 scripts/mailbox_demo.py --discovered` for the five-process proof with transit nodes on both sides of the mailbox.

Every key here (relay key, pickup key, route keys, registered label keys) is a two-key public identity of 128 hex characters ([identity v2](identity-v2-spec.md)); the mailbox's authenticated boxes use the X25519 half only. Old 64-hex keys, single-key identity files and an old relay store (`*.mailbox.json` from an earlier identity) are refused with a clear message and never cleared; `pathweft identity archive-old --dir <state dir>` sets them aside.

To configure your own three processes:

1. Add `"mailbox": {"trusted_wall_clock": true}` to the relay's config and give it a fixed loopback listen port. Set `max_wait_ms` to change the relay's 24-hour holding limit. Set `trusted_wall_clock` only on a host that can track elapsed time across restarts. A mailbox unused for 90 days is removed, but never in the first 7 days after a relay start; set `idle_removal_ms` to change that, or `0` to turn it off (see [idle mailboxes](mailbox-invites-spec.md#idle-mailboxes-e-22-3-december-2026)).
2. On Bob's node, use `pathweft identity new --out pickup.key` to create a separate private pickup identity, and `pathweft mailbox new-label` to create a label for Alice. On the relay host, run `pathweft mailbox register --socket relay.sock --label <label> --public-key <pickup-public-key>`.
3. Add the following to Bob's config, substituting the correct address, key and label. Keep `pickup.key` private to Bob. Alice and Bob must pin each other's ordinary contact keys.

   ```json
   {
     "pickup": {
       "relay": {"address": "127.0.0.1:4501", "public_key": "<relay-public-key>"},
       "identity": "pickup.key",
       "labels": ["<label>"]
     }
   }
   ```

4. On Alice's node, run `pathweft mailbox queue --socket alice.sock --to <bob-id> --message "hello" --relay-address 127.0.0.1:4501 --relay-key <relay-public-key> --label <label>`. Use `--ttl-seconds` to change the 24-hour default. `pathweft outbox --socket alice.sock list` shows the relay's storage result and Alice's delivery status.
5. Start Bob's node and check `pathweft inbox --socket bob.sock list`. The prototype uses the ordinary receipt path. Add a route from Bob to Alice to get a delivery receipt. Alice can also use an ordinary route to Bob to request a missing receipt.

## Use discovered paths

1. Configure only adjacent `links` on the nodes. Alice and Bob pin each other as ordinary contacts for message authentication and end-to-end receipts.
2. Generate a separate route identity for Alice with `pathweft identity new --out mailbox-route.key`. Add `"mailbox_route": {"relay_key": "<relay-public-key>", "identity": "mailbox-route.key"}` to her node config. Bob can use his existing pickup identity for the same purpose by setting the filename to `pickup.key`.
3. Add the public route keys for Alice and Bob to `mailbox_route_contacts` on the storage relay. The relay pins those keys for discovery and associates each registered deposit label with Bob's pickup public key. The relay can link repeated traffic from a provisioned route key.
4. Leave the address out of Bob's `pickup.relay` configuration and omit `--relay-address` from Alice's `pathweft mailbox queue` command. The normal receipt path can also be discovered when both contacts are reachable.

## Deposit, pickup and confirmation

1. **Prepare a mailbox.** Bob chooses the relay and pins its public key. Pathweft creates a mailbox key pair and a deposit label for Alice. Bob keeps the private key and shares only the relay details and deposit label with Alice. For this prototype, provision the relay with the label and mailbox public key through its private local control interface. The relay gains no permanent personal key from this provisioning record. Unregistered labels are rejected before storage is allocated.
2. **Deposit while Bob is away.** Alice's outbox sends one encrypted copy to the relay with the label, a random copy ID and the remaining waiting allowance. Wrap the existing authenticated message envelope in a sealed box to Bob so the relay cannot read the endpoint IDs from the envelope. Persist the exact copy ID and sealed bytes before sending so retries can reuse both. The relay checks bounds, clears expired copies and either persists the new copy or declines it. The reply means the relay accepted storage and Alice keeps her outgoing message pending.
3. **Pick up.** Bob's service checks its configured relay when it has a path and on a paced schedule while it stays connected. The relay checks the mailbox credential before serving copies. Bob opens each copy, verifies Alice using the existing pinned-contact policy and passes the original message ID and envelope to the durable inbox. Receiving the same valid message again reuses the saved record.
4. **Confirm saving.** After the inbox has saved or recognized the retained message, Bob acknowledges that specific copy using the mailbox credential. The relay checks the acknowledgment and persists deletion. The sender still needs the ordinary end-to-end receipt to mark its outgoing message delivered. If the receipt has no path back, delivery status stays pending until it can be confirmed. Receipt recovery continues to use the original message ID.

## Credential and copy binding

The prototype uses existing libsodium operations. The recipient generates a separate key pair for collection, and the relay uses authenticated boxes between that key and its own pinned key. Each exchange binds the operation, mailbox label and fresh challenge in the protected data. Each acknowledgment must match the copy served on that connection. Enrollment and revocation over the network are done by [invite codes](mailbox-invites-spec.md). Deposit labels do not rotate automatically; a contact's label is replaced only when that contact is cut off (owner decision D-9, 1 Dec 2026). There is no lost-key recovery in version 1, because copies are sealed to the recipient's identity. A deliberate in-person identity move comes later (owner decision D-10, 1 Dec 2026; PENDING E-21).

Deposit labels allow submission only. Each deposit exchange uses an ephemeral key with the relay's pinned key and authenticates the reply against the challenge and copy ID. Collection and deletion need Bob's mailbox credential even when someone else learns the label. An authenticated acknowledgment expresses Bob's approval to delete one copy. The recipient saves the copy durably before acknowledging it.

The relay can see a label, the associated mailbox public key, copy sizes and activity timing. It can correlate repeated operations on a label and infer relationships between labels collected together. The sealed copy protects the original message and endpoint IDs from the mailbox relay. Manually routed end-to-end receipts have the metadata exposure of the ordinary [transport protocol](protocol.md).

## Lifetime, retries and bounds

- **Waiting allowance.** Apps can choose from one second to seven days, with 24 hours as the default. Each retry carries the remaining allowance without extending a previously accepted copy's deadline. The relay uses elapsed time and, when configured, a trusted wall clock to account for downtime. On an untrusted restart or clock rollback behind the last saved state, the relay expires previous payloads and retains bounded duplicate-suppression records.
- **Duplicate deposits.** Identical repeats of a live copy return the existing acceptance. The relay rejects conflicts and keeps a compact record after delivery or local expiry through the original sender allowance estimated on admission. That record suppresses a delayed deposit retry even if the relay's holding limit was shorter. Replay protection lasts while the record is retained: since 1 December 2026 (E-20) a record can be dropped earlier when its label holds 32 or the relay 1024 (see the caps below), and a dropped record lets a late retry be stored once more.
- **Per-label, per-mailbox and relay-wide caps (changed 1 December 2026, E-20; owner decision D-9).** Waiting copies: at most 8 per label, 32 per mailbox (all labels of one pickup key, a quarter of the relay) and 128 per relay; a deposit over any of them is declined. A delivered or expired copy leaves a marker that recognises a late repeat (answered `Retired`). Markers never count against a deposit limit. A label keeps at most 32: past that, its own soonest-expiring marker is dropped. The relay keeps at most 1024: past that, the soonest-expiring marker of the mailbox holding the most markers is dropped. A dropped marker only means a late repeat is stored once more, and the recipient's inbox recognises the duplicate. The relay has 128 registered labels and a 4 MiB encoded storage ceiling; the largest valid state measures 3,249,672 bytes (a test; 3,245,448 before E-22 added two fields per account). Each page carries one copy of up to 16 KiB sealed. Tests check that its protected wire frame fits within 32 KiB. The tests pass on the M1, on Linux and on the Pi Zero W (3 December); the owner confirmed these numbers on 3 December 2026 ([report](../work/e20-relay-mailbox-limits-m1-2026-12-01.json), [Pi run](../work/pi-s3-part1-2026-12-03.json)). An older build refuses a file holding more than 128 records, or more than 32 on one label.
- **Pickup scheduler.** One worker checks up to 16 labels for the configured relay in rotation. It checks at startup, waits 250 ms after a page or two seconds after an empty page, and backs off from four to 30 seconds on failures. A scheduled cycle can request discovery if the route is missing.
- **Hops.** Direct deposit and pickup each use one handoff. For discovery, the relay records the measured deposit hops on first admission. Each intermediate node subtracts one hop, and the relay sends the copy to the recipient with only its remaining allowance. The recipient checks the combined count against the original sealed budget before saving. A relay that falsifies the mutable hop count can misreport distance.
- **Exchange bounds.** A routed exchange uses up to 32 local session slots, one buffered response per session and the same bounded authenticated messages as direct TCP. Transit nodes forward sealed data and have no mailbox session state.

Outbox version 4 keeps the stable sealed copy and original lifetime for retries across sender restarts. It reads versions 1 through 3. Since 4 December 2026 (E-16 follow-up) the owner's direct `queue` accepts up to seven days too (`ttl_ms` up to `604800000`; `pathweft queue` now defaults to 24 hours (it was one hour), and `queue_mailbox` keeps its 24-hour default). A forward-secrecy hello and reset stay at 24 hours.

## Acceptance tests

| Case | Expected result |
|---|---|
| Bob is offline when Alice deposits. The relay restarts with a trusted clock. Bob starts later. | The same sealed copy survives and automatic pickup saves exactly one durable inbox record. |
| Bob stops after receiving a copy but before saving it, or the inbox rejects it. | The relay still holds the copy. No deletion acknowledgment or endpoint delivery receipt is sent. |
| Bob saves the message and the acknowledgment is lost. | A later pickup deduplicates the message and can acknowledge it again. |
| A client has Alice's deposit label but supplies the wrong mailbox key or repeats an old challenge. | Pickup and deletion fail, and the record stays. |
| A valid acknowledgment refers to another label or copy ID. | The other copy stays. A duplicate valid acknowledgment is harmless. |
| The label, mailbox or relay reaches its quota of waiting copies (8, 32, 128). | Expired copies are cleared first. Accepted unexpired copies stay and an oversized or excess deposit is declined. Alice's outbox retains the message. Delivered copies never count (E-20). |
| The same deposit returns after delivery or a retry arrives immediately before expiry. | The copy is suppressed while its deletion record is retained. A repeat never resets the original deadline. |
| Connectivity repeatedly changes or the relay is busy. | Pickup requests respect the configured pacing, and only one cycle runs at a time. |
| A relay examines its stored records or normal logs. | Records contain opaque routing metadata and sealed bytes. They exclude message text, permanent personal IDs and private keys. |

## Verification and next scope

The three-process test covers offline deposit, abrupt sender and relay restarts, wrong pickup credentials, rejection before inbox save, lost save acknowledgment, inbox deduplication after recipient restart, end-to-end receipt, and relay metadata checks. The five-process test covers discovered routes, offline deposit and pickup through different transit nodes, relay restart, four counted hops and an end-to-end receipt without manual routes. Rust tests cover copy and challenge binding, store limits, expiry, clockless restart, pacing intervals and frame size. The Android bridge has a separate software proof for sending and collecting. [Android mailbox setup](android.md#offline-mailbox-setup)

### Hardware results (21–22 November 2026)

- **Pi Zero W, 21 November:** the three-process test passed 6 of 6 on the Pi itself (plain twice, `--discovered` twice, `--channels` twice; the ARMv6 build from the desk check). All three processes ran on the Pi over loopback, so this proves the mailbox logic on that hardware, not a radio path ([report](../work/evening1-mailbox-pi-2026-11-21.json)).
- **Two Bluetooth hops, 22 November:** `scripts/ble_mailbox_demo.py` ran the mailbox with no IP addresses, from the M1 through a Moto g52 to the Linux workstation, and passed 5 of 5 checks in one run: invite redemption, offline deposit and pickup after a relay restart, the reverse direction, and account revocation ([report](../work/ble-moto-g52-mailbox-2026-11-22.json)). An earlier attempt the same hour failed its first invite redemption because route discovery took longer than its 3 s limit; the report records it. The relay and the second peer shared the workstation. Not covered: the Pixel for this test, the Pi, a repeat series, and a run with WAN unplugged.
- **Invite codes on phones, 22 November:** the Pixel 9a (camera scan) and the Moto g52 picked up offline copies over Wi-Fi LAN and survived a force-stop and revocation ([Android results](android.md#mailbox-invite-codes-on-android-17-emulator-22-november-2026)).

## Where the node keeps its mailbox labels (M1) and the contacts' mailboxes (M2)

Two different lists are easy to mix up. Both belong to the node, and neither is shown to a third-party app.

**M1: the labels you issued.** A **label** is the private address a contact uses to leave mail at *your own* relay mailbox. M1 says which label you gave to which contact. Blocking a contact removes their label from the relay, so M1 is what lets the node do that by itself.

- **Where.** In the mailbox client file beside the control socket, `<control socket>.mailbox-client.json`. File version 2 adds two fields to version 1: the contact-to-label list (`contact_labels`) and a short list of labels still waiting to be removed at the relay (`pending_removals`, at most 64). Version 1 files load as they are and become version 2 when they are next written. A version 1 file that holds `contact_labels` or `pending_removals`, even as an empty list, is refused untouched: a version 1 program would reject the names. An unknown version is refused and the file is not touched. A label may sit in only one of the two lists, and every label must be one the account holds. When the node leaves the mailbox or joins another relay, both lists are dropped.
- **Revoked labels are never reused (D-9).** Blocking moves the label from the map to the pending list. The node keeps picking up from it until the relay confirms the removal. The request `mailbox_add_label` refuses a label that is pending.
- **Retry.** A background worker repeats the removal, waiting longer after each failure (the same 2 to 30 second schedule as pickup), until the relay answers "removed" or "that label is unknown". Each success is reported with a `mailbox_label_removed` event and each failure with `mailbox_label_removal_failed`.
- **Requests.** `mailbox_add_label` takes an optional `contact` (the node remembers the label for that contact), `mailbox_contact_labels` lists the map and the pending list, and `mailbox_import_contact_labels` accepts a map handed over by Android (at most 16 entries; entries that do not match the account are skipped and a blocked contact's label is queued for removal; if the map cannot be saved, the whole request fails so the caller can hand the same map over again). `mailbox_redeem` also accepts `contact_labels`.
- **Command line.** `pathweft mailbox label add --contact <node ID>`, `pathweft mailbox label contacts`.
- **Limit.** A node whose mailbox is set in the settings file (`pickup`) has no client file, so it keeps no M1.

**M2: the mailbox each contact gave you.** M2 is the other direction: for each contact, the relay mailbox that contact gave you and the deposit label they gave you for it. The node uses it to leave your messages for them when they cannot be reached directly (see [automatic drop-off](outbox.md#automatic-mailbox-drop-off-e-16-follow-up-4-december-2026)).

- **Where.** In its own file, `<control socket>.mailbox-drops.json` (version 2; older manual entries still load; mode `0600`; at most 256 contacts and 128 KiB; bound to the node's identity like the block list, so `identity archive-old` sets it aside). A newer version, another identity's file, a duplicate contact, your own node ID or a nil label is refused without changing the file.
- **How it is set.** A pinned contact can send a signed update. To override it by hand, use request `mailbox_drop_set` with `contact`, `relay` (address and public key) and `label`, `mailbox_drop_clear` with `contact`, and `mailbox_drops` to list them. A full store (256 entries) does not fit one 32 KiB reply, so `mailbox_drops` answers a page at a time: 64 entries ordered by contact, with an optional `start` (the first contact to include) and a `next` in the reply (the `start` of the following page, null on the last). The contact must already be pinned. A manual target needs a relay address or your own discovery route to the relay. The `drops` list is shown to the owner only.
- **Command line.** `pathweft mailbox drop set --socket S --contact ID --label UUID --relay-key KEY [--relay-address ADDR]`, `pathweft mailbox drop clear`, `pathweft mailbox drop list` (it fetches every page and prints one list).

For E-33, a label confirmed for a pinned contact can be sent as a signed update. Removing the label also withdraws the advertised target. The relay still needs to revoke the label to stop deposits. A valid signature from a contact does not replace authentication of the relay. [Contact mailbox updates](contact-mailbox-spec.md)
