# Interface for other apps — design decisions

**What this is.** How other apps use Pathweft: encrypted app channels, owner approval of each app inside the Pathweft app, and the Android and desktop ways to ask. Design started with the owner on 18 November 2026.

**Status, 22 Nov 2026 (updated 4 Dec 2026).** The desktop and Android prototypes have app channels and approval, edit and revoke for one channel and selected contacts. Two-app approval checks passed on the Android emulator (by touch, twice under identity v2, 21 Nov) and on the Moto g52 (Android 16, 21 Nov, LAN mode over USB from the M4). The approval proof has not been rerun on the Moto's new LineageOS 24 build or on the Pixel, nor over Bluetooth. Per-app storage limits, expiry, background wake and the stable SDK were decided on 1 Dec 2026 (decision 8, D-7). The app requests are written down as a versioned protocol in [app-protocol](app-protocol.md) (E-17 part 1, 4 Dec 2026; preview). Per-app shares, expiry and queued app sends are built in the node and CLI (4 Dec 2026: E-15 part 1, E-16), and Android's App access space screen and uninstall cleanup passed on the emulator (E-15 part 2); Android's new `queue`, `outbox`, `outbox_cancel` and `outbox_forget` provider operations and the cancel on revoke and uninstall are JVM-tested only, while wake and the stable SDK are not built yet ([PENDING](../PENDING.md) E-8, E-17).

## Try app channels on the desktop

Use the regular pinned contacts and node configuration. Give a send, queued send or mailbox deposit an optional `--channel`. Choose a dot-separated name up to 64 ASCII bytes. Each segment starts with a lowercase letter and can contain lowercase letters, digits and underscores. Use the same name on both devices. [Desktop setup](desktop.md)

```sh
pathweft send --socket "$sender_socket" --to "$recipient_id" \
  --channel org.example.chat --message "Hello from the chat channel"
pathweft inbox --socket "$recipient_socket" --channel org.example.chat list
pathweft inbox --socket "$recipient_socket" --channel org.example.chat read --message-id "$message_id"
```

Use the same `--channel` selection for `inbox forget`. Omitting it selects the original untagged messages. Pathweft authenticates the channel name with the message text and keeps both in ciphertext in the saved inbox. The recipient node returns a receipt after saving the message. Each inbox command checks the selected channel, including reads and deletes by message ID. Tagged text stays out of the endpoint's received-text log.

These commands use the owner control socket. Each app channel has its own share of the inbox, and app messages expire after 7 days (see [app shares and expiry](#app-shares-and-expiry-e-15)). Background wake is decided (decision 8) but not built. Upgrade the recipient node before sending tagged messages. A node downgrade also cannot load an inbox that retains a tagged message.

With a built CLI, `python3 scripts/mailbox_demo.py --binary target/debug/pathweft --channels` runs the local five-process proof. It checks two tagged inboxes and legacy text, immediate and queued delivery, a mailbox deposit while the recipient is stopped, and inbox selection after restart.

## Approve a desktop app

Start the node with `pathweft node --config "$config" --app-access`. Set `control_socket` below to the socket path from that config. Pathweft adds an app socket at `"$control_socket.app"` in the same private directory. Choose a new pass file path in a private directory for the requesting app.

```sh
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" \
  request --channel org.example.chat
pathweft apps --socket "$control_socket" list
pathweft apps --socket "$control_socket" approve --request-id "$request_id" \
  --contact "$contact_id"
```

Check the request ID from the app against the pending entry shown by Pathweft before approving. Repeat `--contact` with the node ID of each pinned contact, up to **32 distinct contacts** per app. An empty list grants access to zero contacts. Run `approve` again with the full replacement list to change an approval. A refused edit leaves the previous approval in place. Use `revoke --request-id "$request_id"` to deny or remove access. If the app loses its pass, revoke its request and approve a new one.

One approved pass can use a channel at a time. The registry holds up to 16 pending and approved requests in total. `pathweft apps list` prints them together. On the owner socket, start with `app_list` alone. If a reply contains `next_start`, send that value as `start` along with the returned `revision` to read more. Each grant stays on one page. If approvals change or the node restarts between pages, repeat the listing from the beginning. Earlier approvals keep their original contact lists and Groups settings.

After approval the app can send immediate text, queue messages for background delivery (with optional lifetime and hop count), list, cancel and forget its own queued sends (at most 8 outbox places per app, see [Limits of the outbox](#limits-of-the-outbox-d-16)), and list, read or forget retained text from its selected contacts in its own channel.

```sh
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" status
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" \
  send --to "$contact_id" --message "Hello from the approved app"
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" \
  queue --to "$contact_id" --message "Hello when reachable" \
  --lifetime-ms 604800000 --hops 3
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" outbox
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" \
  outbox-cancel --message-id "$queued_id"
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" \
  outbox-forget --message-id "$finished_id"
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" inbox
```

`status` prints the pass's access status (`none`, `pending` or `approved`), the protocol version and status, and the features the node supports. It works before approval and without a pass file (the status is then `none`). Every request and answer is listed in [app-protocol](app-protocol.md).

The `read` and `forget` commands use `--message-id`, plus `--source` when two senders used the same id ([inbox](inbox.md#one-id-from-two-senders-version-6-optional)). `queue` accepts optional `--lifetime-ms` (`1000` to `604800000`, which is 7 days; default 24 hours) and optional `--hops` (`1` to `8`, default `8`; a hop is one handoff between two devices). The service checks the pass with every request. Revocation blocks new operations, and a send that was already authorized can finish. Revoking an approved app also cancels its waiting outbox entries (D-16). Retained messages remain available through the owner inbox until forgotten. The app cannot change routing, grant permissions, or read the owner inbox or other apps' outbox entries through the app socket.

Direct clients can use one length-prefixed JSON request per local socket connection. The four-byte length is unsigned big-endian and limited to 32 KiB. Use `request_access` with a `channel` to get a `request_id` and pending `pass` in the response result. The full list of operations, fields, answers and errors is in [app-protocol](app-protocol.md). In short, `access_status` (with an optional `pass`) works without approval and tells the protocol version, its status and the supported features. Approved operations are:
- `send` with `to` and `message` (immediate only, 3-second deadline);
- `queue` with `to`, `message`, optional `lifetime_ms` (integer `1000`..`604800000`, default 24 hours) and optional `hops` (integer `1`..`8`, default `8`), saving the message in the node's outbox and returning its delivery metadata (`message_id`, `recipient`, `state`, `hops`, `created_at_ms`, `expires_at_ms`, and retry counters);
- `outbox` (returns `entries` with delivery metadata for this app's own queued messages to its approved contacts, and no message text);
- `outbox_cancel` with `message_id` (cancels one of the app's own entries that is still waiting unsent) and `outbox_forget` with `message_id` (removes one of the app's own entries that is not waiting or in flight, which gives its outbox place back). Any other id, including another app's, fails exactly like an unknown id;
- `inbox`, and `inbox_read` or `inbox_forget` with `message_id` (and `source`, the sender's node ID, only when two senders used that id).

Each approved operation requires the `pass` field, a 64-character hex string. Pathweft records its verifier and the grant in a private state file. The CLI saves the pass to a mode-0600 file and prints the request ID. This desktop prototype trusts the local OS account. A program with that account's filesystem access can reach the owner socket or copy a pass, so this permission flow does not isolate hostile software running as the same user.

Run `python3 scripts/app_access_demo.py --binary target/debug/pathweft` for the three-process desktop approval proof.

## Group status for apps (D-39)

An app can ask which groups of its own channel exist and whether the owner needs to act. It is built for the desktop node and, since 7 December 2026, for the Android provider too (see [Group status on Android](#group-status-on-android-d-39-7-december-2026)). On Android it passed its JVM, native bridge and emulator tests (office-linux emulator pw37, API 37, 7 December 2026); it has not run on a phone.

**The groups permission.** It is off for every app. Only the owner turns it on, for an app that is already approved, with a command on the owner socket. It changes no contact in the grant. Approving the app again leaves it as it was. Revoking the app removes it, and a new request starts with it off.

```sh
pathweft apps --socket "$control_socket" groups --request-id "$request_id" on
pathweft apps --socket "$control_socket" groups --request-id "$request_id" off
```

`apps list` shows `"groups": true` for an app that has it. An app without it is listed exactly as before. A request that is still pending, or unknown, cannot be given the permission. The node checks the permission again on every `group_status` request, so turning it off stops the replies at once.

**The request.** The app sends `group_status` with its `pass` and an optional `start`. From the command line:

```sh
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" group-status
```

The reply is a page of `groups`. Each row has four fields and nothing else:

- `group`: the group ID;
- `name`: the name signed into the group when it was created;
- `owner_is_member`: whether the owner is a member now;
- `key_approval_needed`: whether a replacement key is waiting for the owner to approve or refuse it in Pathweft.

When more rows remain, `next_start` says where the next request begins. Otherwise it is empty. The command-line tool reads every page and prints one `{"groups": [...]}`.

**What the app sees.** Only groups whose signed create names the app's own channel. Groups of other channels do not appear, and their IDs are not in any error. The reply never shows members, routes, invitations, counts or capacity. The app learns nothing about who the owner has blocked. Blocking a member, or the old or the new identity of a replacement, changes no byte of the reply. The answer is read from the checked membership log and the owner's exact key decisions. It does not use routes or invitation cleanup. This covers how the reply is read, not what the log holds: a blocked member's events are not taken directly, so if a blocked admin is the only one who could pass on a removal or a new name, the log, and so the reply, changes only when another member passes it on (D-24 item 4). The owner approves invitations and key changes in Pathweft, not in the app.

An app without the permission gets `app has no groups permission`. A pass that is not approved gets the usual `app pass is invalid or access is not approved`.

Since 15 December 2026 `access_status` lists the feature `groups` on a node that has these operations (E-17). It does not say whether the owner turned Groups on; `group_status` does, by answering or refusing (D-40).

## Desktop group history and delivery

On desktop, turning on **Groups** also lets the app create groups, invite approved contacts, read, send, retract, forget text locally and manage delivery records. The node checks the pass and permission again before returning a read or committing a write. For an existing group it checks the signed channel and current membership. A group from another channel, an unknown group and one the owner has left all give the same error. Android apps have the same operations through the provider: see [Group operations on Android](#group-operations-on-android-15-december-2026).

```sh
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" group-create --name "Hiking club"
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" group-add --group "$group" --contact "$contact_id"
```

`group-create` returns a `group` ID. The pass supplies the channel. `group-add` asks Pathweft to send an invitation. The owner must be an admin and the selected contact must be pinned, unblocked and still in this app's grant. `invited: true` means the invitation was saved locally. Pathweft can deliver it later. Only the recipient can accept the exact addition in Pathweft. Until then the group has no new member. A group can have up to four outstanding invitations from this node at a time, one per contact (E-74): a second `group-add` for the same contact says `this person already has an outstanding invitation to the group` until the first is accepted, declined or expires; a fifth for the group says `group already has 4 open invitations; invite the next person once one of them is accepted, declined or expired`; and one that would let the members and the open invitations together pass the group's 25 places says `the group's members and open invitations already fill its 25 places; invite the next person once an invitation is declined or expires` (when 25 members are already in the group, staging can return `could not prepare group invitation` first). Every open invitation also counts toward the node's eight pending invitations; when those are full the app is told only `could not save group invitation`, because that count includes the owner's other groups. Invitation details, decisions and key approvals are available only to the owner.

```sh
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" group-messages --group "$group"
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" group-message-read --group "$group" --message-id "$id"
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" group-outbox --group "$group"
```

`group-messages` and `group-outbox` each print **one page** of up to four rows, oldest first within the page. Start at the latest page. For the next older page pass `--start` with the returned `next_start`; stop at `null`. These offsets count from the newest visible row at the time of each request. As messages arrive or disappear, refresh from the latest page and match rows by ID. If visibility changes during a history read, the node asks you to refresh rather than returning a stale offset.

- `group_messages` returns `messages`. Each row has `message_id` (64 hex digits), `author`, `seq`, `received_at_ms` and `kind`. A `message` has `text` and `can_retract`. A `retracted` placeholder has neither the text nor the retracting admin's identity. Hidden records, control messages and messages by currently blocked authors do not appear.
- **Order (E-72, D-66, 17 December 2026).** The rows come in the order of writing as far as the signed messages tell it, no longer in arrival order: never above a message whose fingerprint it names in `seen` (directly or through other held items, also retractions, hidden stubs and blocked authors' messages that are not shown), one author's messages by `seq`, and messages that neither orders in the order they arrived, where a message that arrived late counts as arriving when the first message that had seen it arrived. So a message fetched by catch-up after being away stands just above the first message that answered it instead of at the bottom, and when everything arrives in order nothing changes. Every page is a slice of one order of the whole history, so for one state of the history no row is on two pages or on none ([group messages](group-messages-spec.md#what-the-chat-shows-e-72)). `received_at_ms` stays the time this device received the row, so a message fetched later can stand above one with an earlier time.
- `group_message_read` takes `message_id` and returns one such row. A hidden message and a missing ID both give `message unavailable`. Unblocking does not restore text hidden on arrival.
- `group_outbox` returns `records` for retained outgoing messages and retractions. Each has the ID, kind, sequence number, creation and expiry times, `fanout_copies`, `deliveries` and `first_flight_members`. A first flight recorded as `fallback` used the weaker session start. An empty list does not prove every copy used forward secrecy.

### Sending and managing a desktop group message

```sh
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" group-send --group "$group" --text -
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" group-retract --group "$group" --target-msg-id "$id"
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" group-message-forget --group "$group" --message-id "$id"
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" group-outbox-cancel --group "$group" --message-id "$id"
pathweft app --socket "$control_socket.app" --pass-file "$pass_file" group-outbox-forget --group "$group" --message-id "$id"
```

`group-send` reads 1–512 UTF-8 bytes without NUL (`-` reads standard input). `group-retract` queues a signed retraction of a visible message by its author or a current admin. Both take optional `--lifetime-ms` (1,000 to 604,800,000, default one day) and `--hops` (1–8, default 8). A retraction stops further sharing of the original once a member receives it. It cannot erase copies that other people saved.

`queued: true` means the node saved the signed item and its delivery record. Use its `msg_id` as the `message_id` in reads and delivery commands. The reply includes `seq`, `fanout_copies`, `skipped_count` and `skipped_pending_keys` (members whose changed keys are not approved). `first_flight_members` starts empty because the worker seals copies later. Check `group-outbox` for delivery and first-flight updates. A `queued: false` reply gives a `deferred` or `refused` reason. If the node reports a saved item that could not be queued, check history before trying again: the node retries queueing it.

`group-message-forget` removes a visible message or retraction placeholder from this device's chat. It erases the local text and salt, stops further retries and clears the outgoing body and any cached packets. Pathweft keeps a signed header to recognize late copies. Other members keep their copies. To ask them to stop sharing a message, retract it **before** forgetting it.

`group-outbox-cancel` stops only copies still queued that have never been written. It returns the number `cancelled`. `group-outbox-forget` removes **the delivery record**, only when no copy is queued or in flight. Both leave the chat history in place.

Each delivery has only `member` and `state`: `queued`, `in_flight`, `unconfirmed`, `delivered`, `expired`, `cancelled`, `cancelled_removed` or `skipped`. A skipped member is not counted in the fan-out. A retained outgoing message in chat also shows these deliveries. Missing delivery history never means all copies were delivered. Group membership does not give the app permission to message those members personally.

## Approve an Android app

Results by date are in [Tests and evidence](#tests-and-evidence-android-approval).

Identity v2 (19 November 2026): contact choices on the **App access** screen use the node IDs the Rust bridge returns for each saved contact (a node ID is derived from both keys of the identity and the app never computes it). A saved contact the bridge refuses, such as an old 64-hex key, shows the bridge's message. When the owner starts fresh after an older identity, the saved approvals are set aside (kept under a `set_aside_<folder>` entry) and apps ask again. See [Android](android.md#identity-v2-on-android-19-november-2026).

The requesting app asks for access. Open **App access** inside Pathweft, or tap the request notification when notifications are enabled. Select the app, choose which of your pinned contacts it can message, and tap **Approve**. Return to the same screen to edit the contacts or revoke the approval. Choose an empty list to grant access to zero contacts.

Pathweft uses Android's verified caller package and UID to look up the app's signing certificate. The grant is tied to the exact signer set and the current installation. Changing signer or reinstalling requires a fresh request and approval. Apps with a shared UID or unsupported package names are refused. The verified package name is also the channel, using the 64-byte channel naming rules above. [Android caller identity](https://developer.android.com/reference/android/content/ContentProvider#getCallingPackage()), [Android signing information](https://developer.android.com/reference/android/content/pm/SigningInfo)

Android apps can call `ContentResolver.call` on `content://com.pathweft.app.apps` (`content://com.pathweft.app.debug.apps` in a debug build). Declare that provider authority in a `<queries>` entry when package visibility filtering applies. Send a null argument and a Bundle with the exact fields below. The returned Bundle has a `result` string containing JSON with `ok` and either `result` or `error`.

| Method | Bundle fields | Result |
|---|---|---|
| `request_access` | None | Request access and return the same answer as `access_status` |
| `access_status` | None | `status` is `none`, `pending` or `approved`, with `protocol_version`, `protocol_status` and `features` ([app-protocol](app-protocol.md#access_status)) |
| `contacts` | None | List the contact node IDs approved for this app; requires approval |
| `send` | `to`, `message` | Send text immediately in the app's channel and wait up to 3 seconds for the recipient's receipt |
| `queue` | `to`, `message`, optional `lifetime_ms`, optional `hops` | Save text in the outbox (the local waiting list for retries) and return its metadata (`message_id`, `state`, `hops`, `expires_at_ms`, retry counters) |
| `outbox` | None | List `entries` with delivery metadata for this app's own queued messages to approved contacts |
| `outbox_cancel` | `message_id` | Cancel one of this app's own queued sends that was not sent yet (D-16) |
| `outbox_forget` | `message_id` | Forget one of this app's own finished or unconfirmed sends, giving its outbox place back (D-16) |
| `inbox` | None | List retained entries from approved contacts in the app's channel |
| `inbox_read` | `message_id`, optional `source` | Read one retained message in that inbox |
| `inbox_forget` | `message_id`, optional `source` | Forget one retained message in that inbox |
| `group_status` | optional `start` | List the groups of this app's own channel, only when the owner turned on this app's Groups switch (D-39); see [Group status on Android](#group-status-on-android-d-39-7-december-2026) |
| Other `group_…` methods | See [Group operations on Android](#group-operations-on-android-15-december-2026) | Create and use groups of this app's own channel, with the same switch |

In `queue`, `to` and `message` are strings (at most 512 UTF-8 bytes), `lifetime_ms` is a `Long` or `Int` from `1000` (1 second) to `604800000` (7 days, default `86400000` / 24 hours), and `hops` is an `Int` or `Long` from `1` to `8` (default `8`). Passing another type (such as a string for `hops` or `lifetime_ms`) is rejected. `send` stays unchanged (immediate only, 3-second deadline).

Current limits of `queue` and `outbox` (4 Dec 2026):
- **Automatic mailbox drop-off (4 Dec 2026):** if a `queue` entry cannot be delivered directly (six failed tries on the retry schedule), the node leaves it at the mailbox the contact gave the owner, when the owner has set one for that contact. This happens inside the node: the app passes no relay or label, never sees either, and its `outbox` reply is unchanged. The entry keeps its message ID and lifetime, and delivery is confirmed by the contact's receipt as before. Nothing happens for a blocked contact, an entry with one hop, or a contact with no mailbox set. Details: [outbox](outbox.md#automatic-mailbox-drop-off-e-16-follow-up-4-december-2026).
- **Blocked contacts (4 Dec 2026):** `send` and `queue` to a blocked contact fail with the same error as for a contact outside the app's grant ("recipient is outside the app grant"), so the app cannot detect a block, and save nothing. This also holds if the block lands between the app's first check and the save. On Android the app's `contacts` list leaves a blocked contact out (a desktop app has no list of its grant to read). Blocking also cancels the app's waiting entries to that contact. **Known limit (D-20):** the app keeps seeing its own already-queued entries to that contact in `outbox`, now as `cancelled`, so it learns only that its messages were cancelled, not why; it still cannot tell a block from an ungranted contact. `inbox` leaves out a blocked contact's messages, and `inbox_read` and `inbox_forget` answer "unknown message" for them, until the owner unblocks the contact. The owner's own commands are not affected ([blocking](contacts.md#blocking-contacts-e-14-4-december-2026)).
- **Owner lifetime:** the person's own `queue` command accepts the same 7 days an app may use (1 second to 7 days; the command-line default is 24 hours).
- **Manual-route hops:** a hop count below `8` is enforced on manual routes and direct links; discovered paths still enforce only the 8-hop discovery bound ([discovery spec](discovery-spec.md)).
- **Shared outbox:** apps share the node's 64-entry / 1 MiB outbox with the owner, within the caps below.
- **Android testing:** the provider checks are JVM-tested only and have not yet run on an emulator or phone.

### Group status on Android (D-39, 7 December 2026)

**Built in Kotlin and the Rust bridge. Passed JVM and native bridge tests and, on the office-linux emulator pw37 (API 37) on 7 December 2026, the instrumented test `GroupsUiTest#d_appGroupsSwitchGatesGroupStatus` (off by default, answered while on, refused again when off, revoked). Not run on a phone.**

- **The switch.** An approved app has a **Groups** switch in its review dialog on the **App access** screen. It is off after approval. It changes at once and changes no contact in the grant. A pending app has no switch, so it cannot be given the permission. Approving again keeps the switch as it was. Revoking removes it with the rest of the record, so a new request starts with it off. The app list shows "Groups on" in the row of an app that has it.
- **The request.** `group_status` takes an optional `start`, a whole number from 0 up. Any other field, or a negative or non-numeric `start`, is refused like every other unknown field. Without the switch the app hears `app has no groups permission`, the same words as on the desktop, and the answer names no group. A pending or unknown app hears the usual "not approved" answer.
- **The reply.** The same rows as on the desktop: `group`, `name`, `owner_is_member` and `key_approval_needed`, for groups of the app's own channel only, with `next_start` when more rows remain. It never shows members, routes, invitations, counts, capacity or blocks. The Android provider asks the node for the reply, so the rows are identical to the desktop's.
- **Switching off.** The provider checks the switch before it asks the node and again after the node answers. If the owner turns the switch off in between, the app gets the refusal and no rows.
- **Where the check lives.** The provider passes `groups: true` to the Rust bridge only for a group operation with the switch on. The node's `request_for_app_grant` checks the flag. The older `request_for_app` entry point supplies `false`.

### Group operations on Android (15 December 2026)

**Built in Kotlin and Rust. The Rust node, bridge and CLI tests and the JVM tests pass on amans-workstation. On office-linux (16 December, `f137a3d`) the four APKs build for both CPU types with 310 of 310 JVM tests and no lint errors, and two fresh passes on emulator pw37 succeed: the uninstall test, the contact picker at its limit, the full instrumented suite, `GroupsUiTest#d_appGroupsSwitchGatesGroupStatus` with a probe app that creates, writes and reads its own group, and the approval demo. Not run on a phone.** [Report](../work/e7-android-app-groups-2026-12-15.json)

The Groups switch now lets an approved Android app use groups of its own package, as [on the desktop](#desktop-group-history-and-delivery). An app whose switch was already on gets these operations too. The switch's text in Pathweft says so.

| Method | Bundle fields | Result |
|---|---|---|
| `group_create` | `name` | `group`: the new group's ID |
| `group_add` | `group`, `contact` | `invited: true` after the invitation is saved. Only the invited person can accept it, in Pathweft |
| `group_messages` | `group`, optional `start` | `messages` (up to 32) and `next_start` |
| `group_message_read` | `group`, `message_id` | One visible message or retraction placeholder |
| `group_send` | `group`, `text`, optional `lifetime_ms` and `hops` | `queued`, `msg_id`, `seq`, `fanout_copies`, `skipped_count`, `skipped_pending_keys`, `first_flight_members` |
| `group_retract` | `group`, `target_msg_id`, optional `lifetime_ms` and `hops` | The same fields, for a retraction by the author or an admin |
| `group_message_forget` | `group`, `message_id` | `forgotten: true` after erasing the text on this phone only |
| `group_outbox` | `group`, optional `start` | Text-free `records` (up to 4) and `next_start` |
| `group_outbox_cancel` | `group`, `message_id` | `cancelled`: how many never-written copies stopped |
| `group_outbox_forget` | `group`, `message_id` | `forgotten: true` after removing the delivery record |

`group`, `contact`, `message_id` and `target_msg_id` are 64 lowercase hex digits. `start`, `lifetime_ms` and `hops` are a `Long` or `Int`, with the limits of `queue`. The desktop and Android go through the same checks in the node and give the same answers, so the meaning of each field is [described once](#desktop-group-history-and-delivery).

- **Whose groups.** The channel is always the verified package name; the app cannot name one. A group of another app, an unknown group and one the owner has left all give `group unavailable to this app`. The built-in chat's groups belong to Pathweft. Their channel is `com.pathweft.app` in every build, and no app gets that one.
- **Whom it can invite.** Only a contact in the app's grant that is pinned and not blocked, and only while the owner is an admin of the group.
- **What stays with the owner.** Accepting or declining invitations, key changes, leaving and forgetting groups. The provider has no method for them.
- **When the permission is checked.** Right before the node is asked and again before the app gets the answer. After a revoke or with the switch off, the app hears the refusal and nothing the node said. A request that is already running when the owner changes the permission can still finish, like a one-to-one message. (The desktop node keeps its own grants and checks them at the moment of saving.)
- **After a timeout.** The provider waits six seconds. A send that timed out may still have been saved, so read the history before sending the same text again.
- **Uninstalling the app (D-17).** Pathweft ends its approval, erases the stored text of its groups and stops their waiting copies. Signed headers and retractions stay, and so do the groups: the person remains a member and can leave in Pathweft. Text that arrives later is stored as usual. If Android never reported the uninstall, the same cleanup runs when a new installation of the app asks for access, before it can be approved. Pathweft knows it by the install time, which it also keeps for the last 64 apps the owner revoked. A report that comes after the owner has approved the new installation cleans up nothing, because what is stored then belongs to it. A cleanup that is still waiting runs before the app gets any answer. Text in a saved history that cannot be read cannot be erased there; its waiting copies are, and Pathweft shows a message. Revoking an app only stops its requests.

### Built-in Android chat (15 December 2026)

The [built-in chat](android.md#built-in-group-chat-15-december-2026) uses the same restricted operation parser through the private, in-process Android host. The host fixes the channel to the installed package and supplies the selected contact only for an invitation. `group_activity` is for the built-in chat only; the provider does not offer it.

- `group_create` signs the group name and the host's channel. `group_add` needs an admin and a granted, pinned, unblocked contact. It proposes an invitation; the recipient still decides in Pathweft.
- `group_messages` starts with the latest 32 visible rows in the order of writing (E-72, [as above](#desktop-group-history-and-delivery)). Pass `next_start` as `start` for older rows. For the built-in chat only, the reply also has `last_arrived`, the ID of the visible row that arrived last, and the chat may pass such an ID back as `since`; the reply then has `earlier`, how many visible texts of other members (not retracted) arrived after it and stand above a visible row that arrived no later than it, `earlier_ids`, the `message_id`s of all of them on any page (at most 256; added in the E-72 review, a caller that does not know it ignores it), and each such row on the page has `earlier: true`. `earlier` counts only rows that arrived after `since`: a row that was there already and moved up, because a message that arrived later had seen it, is not counted. A `since` that names no visible row (forgotten, its author blocked, pruned) gives neither `earlier` nor `earlier_ids`. Another app gets none of these fields and is refused if it passes `since`. A retracted message has no text. Control records and blocked authors are omitted. Only the sender's visible texts can include `deliveries`: a list of `member` and `state` from the retained outbox record, including `skipped` without the private reason. An empty list means there were no recipients. Missing delivery history makes no claim about receipt. For the built-in chat only (D-56 step 2, 16 Dec 2026), an entry also has `left` (when and over what the copy first left, see [group messages](group-messages-spec.md#structure-of-one-group-outbox-record)) and `confirmed_ms` (when its receipt came) once they are known. Android's bridge tells the node so for the channel `com.pathweft.app`, which no other app can have; another app never gets them, because they are about the person's network.
- `group_activity` takes a group ID and returns the last visible row in the order of writing, the one the chat shows at its bottom, as a preview (or `null`) and the retained, visible incoming message IDs for local unread counts. The counts go by ID, so the order does not change them. It requires the same channel and membership as a chat page. A retraction can leave a placeholder but never contributes to the count.
- `group_send` and `group_retract` require current membership. A retraction needs a visible target and author or admin authority. Check `queued` even on a successful reply: `false` means the write was refused or deferred. `fanout_copies` counts queued copies, not receipts.

Personal conversations in [Inbox](android.md#inbox-and-notifications-15-december-2026) use a separate, owner-only `personal_messages` host call. It reads retained personal texts from the inbox and outbox, not app channels or protocol traffic. It is not an app operation, with or without the Groups switch. Since D-56 step 2 a row of the person's own text also has `left` and `confirmed_ms` once they are known, and `gave_up: true` when it was sent but its lifetime ended without a receipt ([outbox](outbox.md#when-a-text-left-and-was-confirmed-d-56-step-2-no-new-version)).

### Limits of the outbox (D-16)

Decided by the owner and built on 4 Dec 2026. An app's finished sends (delivered, expired or cancelled) keep their place in the outbox until they are forgotten, so apps could fill it. These rules stop that and leave room for the person and for the node's own forward-secrecy messages. The full rules and the file format are in [outbox](outbox.md#app-entries-and-their-limits-d-16).

- **Caps.** One app holds at most **8** outbox entries and all apps together at most **24**. Every entry counts in any state. At a cap, `queue` fails with a clear error, saves nothing and does not use up a forward-secrecy message number. The person's own entries are not limited, so at least 40 of the 64 places stay for them and the node.
- **Cleanup.** A finished entry is removed automatically 24 hours after it finished, only while the device clock is set. An entry still waiting is never removed.
- **Cancel and forget.** `outbox_cancel` and `outbox_forget` (above) let an app give places back sooner. They reach only that app's own entries.
- **Revoke and uninstall.** Revoking an app, or Android reporting it uninstalled, cancels its waiting entries (`queued`, `in_flight`, `unconfirmed`). They are then removed 24 hours later. Removing only a contact from a grant cancels nothing. Approving the app again does not bring the cancelled entries back. Android saves the revoke and the pending cancel together. Even after reapproval, the worker must finish that cancel and save its acknowledgement before accepting another queue for the app.

The `inbox` reply also has `expired`: how many of this app's messages were deleted for age since the node started (kept in memory, so a node restart resets it to 0; added 4 Dec 2026, E-15). The provider passes the node's reply through unchanged, so Android apps see it. On the Android 17 emulator (4 Dec 2026, twice) an approved app's reply carried `expired: 0` and no `shares`; a non-zero count was not seen on Android, since that needs a day of running time plus 7 days.

An `inbox` row, and the `inbox_read` reply, carries `"unconfirmed": true` when the message arrived on a new secure session that was not yet confirmed (forward secrecy on; E-1, 4 December 2026). The field is absent otherwise, so treat a missing field as "not unconfirmed". It stays on the message until the message is forgotten, and an app sees it only on messages it may already see ([inbox, version 7](inbox.md#the-unconfirmed-flag-version-7-optional)). Show it as a neutral note, not a warning: nothing is proven yet either way.

`source` is the sender's node ID. Send it only when the `inbox` listing holds that `message_id` from two senders: the read or forget then fails without it ("name the sender"). A Pathweft app from before 23 November 2026 refuses the field.

The owner starts the Pathweft network for messaging. Requests, `access_status`, `contacts` and approval work while the network is stopped. The registry holds up to 16 pending and approved apps total. The contact picker shows how many of the **32 contacts per grant** are selected. At the limit, deselect one before adding another (`AppApprovalUiTest#pickerAllows32ContactsAndRefusesOneMore`, with the first approval probe installed and `-e approval_phase picker`). The service checks grants as calls reach its worker, so revocation blocks queued and future calls. An operation already authorized can finish. The inbox remains encrypted at rest, and the approval flow uses Android SDK APIs without a Google Play Services dependency.

For the repeatable emulator test, build the Pathweft debug and instrumentation APKs and enable the separate debug-only caller fixture with `-PpathweftApprovalProbe=true :approval-probe:assembleFirstDebug :approval-probe:assembleSecondDebug` in the Android Gradle build. Install all four APKs on a fresh disposable Android 17 emulator. On the emulator host, run `python3 scripts/android_approval_demo.py --serial "$serial" --binary target/debug/pathweft` with the desktop CLI built. The runner uses two Linux processes over emulator virtual links and restarts the Pathweft app during the proof.

What the test checks: the notification, the private owner screen, denial before approval, restricted send and inbox access, contact edits, revocation, that a revoked app stays blocked, and that another app's pending request survives a Pathweft process restart. Both callers are separate Android packages with distinct UIDs.

### Repeat the approval test on a handset

Build the same four debug APKs with `-PpathweftIsolatedApproval=true` and select the handset's ABI. This gives the owner app, test runner and both callers distinct package IDs so the test has its own identity, inbox and grants. Keep the phone unlocked, install the four isolated APKs, and select the handset explicitly with its ADB serial. On the host, build the desktop CLI and run `python3 scripts/android_approval_demo.py --serial "$serial" --binary target/debug/pathweft --handset-lan "$host_ip" "$handset_ip"`. Use local IPv4 addresses that the phone and host can reach directly. ADB drives the test UI and restarts the test app. The messages and receipts travel over LAN between the test app and two temporary host processes. Uninstall the four isolated packages after the run.

To rehearse a handset run, install the same four isolated APKs on a disposable Android 17 emulator and run `python3 scripts/android_approval_demo.py --serial "$serial" --binary target/debug/pathweft --isolated`. This uses emulator networking instead of LAN addresses; the option refuses anything that is not an Android 17 emulator. Each APK carries both the arm64-v8a and x86_64 native libraries; the x86_64 emulator loads only the x86_64 one, so an emulator run does not exercise the arm64 library, Android 16 or the LAN path. Use the same APK files on the handset.

**Control path.** Use USB adb from the M4 with `--handset-lan` as the proven fallback: on 21 Nov, `adb reverse` lost frames that the phone wrote and closed at once (which is how Pathweft sends), so receipts never arrived, and the M1's adb server dropped its wireless connection several times. On 22 Nov the M1 did drive both phones over wireless adb, using its own adb server on port 5038 (not part of the approval proof). No source explains why wireless worked then, so check before trusting either path ([CONTEXT](../CONTEXT.md#standing-rules)).

### Tests and evidence (Android approval)

| Date | Where | Result | Report |
|---|---|---|---|
| 19 Nov | Moto g52, Android 16 / LineageOS 23.2, office LAN, single-key identity | Passed: request notification, app and contact restrictions, encrypted delivery with receipts both ways, edits, revocation, state after a restart | superseded by identity v2 |
| 21 Nov | Android 17 emulator (office Linux), identity v2, touch entry into **App access** | Three rehearsals passed (two fresh installs, one repeat); whole instrumentation suite twice: 9 passed, 9 skipped by design | [report](../work/android-v2-emulator-2026-11-21.json) |
| 21 Nov | Moto g52, Android 16 / LineageOS 23.2, identity v2, LAN mode, USB adb from the M4 | Passed twice (fresh install, then the same install; 60 s and 62 s). Packages uninstalled afterwards | [report](../work/android-v2-emulator-2026-11-21.json) |
| not run | Moto LineageOS 24 build, Pixel 9a, Bluetooth path | not yet run | |

Two runs on one phone over LAN, with USB adb for control, is the total handset evidence.

### PoC chat app (`:poc-chat`)

`android/poc-chat` (`org.estudely.pathweft.pocchat`) is a standalone third-party proof-of-concept Android chat app built on `AppAccessProvider` with no Google Play Services dependency. It queries `access_status` and `contacts`, sends messages to approved contacts, syncs retained incoming messages without automatically deleting them (preserving Pathweft's receipt replies until the user chooses **Forget**), and persists local conversation history and optional peer nicknames in private app storage.

Enable the module in Gradle with `-PpathweftPocChat=true` (and optionally `-PpathweftIsolatedApproval=true` to target `com.pathweft.app.approvaltest` instead of the debug build `com.pathweft.app.debug`):

```sh
gradle -p android -PpathweftPocChat=true :poc-chat:testDebugUnitTest :poc-chat:assembleDebug :poc-chat:lintDebug
```

**Emulator run, 21 November 2026 (identity v2, commit `7ff2820` plus the header fix in the following commit).** On the office Linux Android 17 (API 37) x86_64 emulator, freshly wiped, with one Linux `pathweft` peer over emulator virtual networking:
- The chat app requested access and showed it as pending.
- Pathweft's main-screen button read **App access · 1 pending**. After the owner chose the peer and approved, the row read **Approved · 1 contact** and the button **App access · 1 approved**.
- The chat app then showed **Access: approved (1 contact)** and listed the peer.
- A message sent from the chat app was delivered with a receipt and arrived in the peer's inbox on channel `org.estudely.pathweft.pocchat`. Two peer replies synced into the conversation ("Synced 1 new message").
- **Forget** removed a reply from Pathweft's inbox. **Clear history** emptied only the local conversation: a refresh brought back only the replies still held in Pathweft's inbox, and never a forgotten one.

The run found and fixed two display bugs: the conversation heading was clipped next to the two buttons, and an old sync notice stayed on screen after a refresh with nothing new. One limit of the setup: the network was started through the debug control, so `ACCESS_LOCAL_NETWORK` was granted with `pm grant` rather than through the in-app prompt. Until it was granted, every send failed with "next hop unavailable before send deadline". One person, one emulator run. A physical phone, Bluetooth, and the nickname dialog are untested.

## App shares and expiry (E-15)

Built 4 December 2026 in the node and CLI (E-15 part 1), from decision 8 and two owner choices made that day. The Android part (E-15 part 2, same day) shows each app's share on the App access screen and deletes an uninstalled app's messages; both passed twice on the Android 17 emulator ([android](android.md#app-inbox-space-and-uninstall-cleanup-e-15-part-2-4-december-2026)).

- **Shares:**
  - Each app channel may hold at most 16 messages and 512 KiB.
  - All apps together may hold at most 48 messages and 768 KiB, so 16 of the 64 places stay for the person's own (untagged) messages.
  - Bytes are each record's saved size, checked when a message arrives.
  - The 768 KiB total was added by the owner on 4 Dec 2026, so that the own places still fit in the 2 MiB file when a contact crafts maximum-size app messages (about 38 KB each). Normal app messages are a few KB, so normal use does not reach it. 48 maximum control-character texts (about 17 KB each) would reach it after about 45.
- **Full share:**
  - A new message for a full share is refused like a full inbox: nothing is saved and no receipt is sent. A `Secure` message's session is not touched, and the sender may deliver it again later.
  - A copy of a message already held is still recognised and receipted.
  - Each refusal raises status `app_share_refused`. The event `inbox_app_share_full` (`channel`, `reason`) is sent once per channel until something is forgotten, expired or deleted.
  - What the sender sees (read from the code; the first two were also seen with a desktop sender and the Android 17 emulator, 4 Dec 2026, twice):
    - A queued send keeps its outbox entry and retries until its lifetime ends, as for a full inbox. Injected redelivery after making room is tested. On the emulator the queued 17th message was delivered after the share was emptied (5 redeliveries, 1 receipt query).
    - A mailbox pickup does not acknowledge a refused copy, so the copy stays on the relay and is offered again until the relay's holding time ends.
    - On direct and protected links the refusal is counted in `rejected` and the link stays up. On the emulator a direct link counted it and a direct send to the full share failed with "delivery not confirmed before timeout".
    - An app's immediate `send` still fails without retrying when the recipient's share is full. An app's `queue` send keeps retrying in the outbox until its lifetime ends (4 Dec 2026, E-16).
- **Seeing shares:**
  - The owner's `inbox` listing has `shares` (`channel`, `messages`, `bytes`, `full`, `expired`) for every channel holding messages, including channels no app was approved for, and for channels whose messages expired since the node started (with 0 messages).
  - On Android the App access screen has an **App inbox space** section: a line for all apps ("Apps use … of 768 KiB; N app places left", and a warning when `apps_full`), then one row per name with its messages and KiB against 16 and 512 KiB, "full: new messages for it are refused", how many expired, and "No app here was approved for this name" for a name without an approved app. Tapping a row asks, then deletes that name's messages (`inbox_forget_app`). It needs the network running.
  - It also has `app_places_left`, `app_bytes`, `apps_full` (the all-apps limits) and the limits (`app_share_messages`, `app_share_bytes`, `app_total_bytes`, `own_reserved`).
  - A share's `full` is only that app's own limit. A message can also be refused because `apps_full` is set, or because it is too large for the bytes left, so a share not marked full can still refuse a large message.
  - Status `inbox` has `app_messages` and `full_shares`.
- **Expiry:**
  - An app message is deleted 7 days after it arrived, read or not. It leaves a forgotten marker, so a later copy of it is not stored again.
  - It runs every minute and before each new message is saved.
  - It runs only while the device clock is set (on or after 1 January 2025, as for the forward-secrecy timers, D-13). An app message saved before the clock was set counts its 7 days from the first time a set clock sees it.
  - **Start grace (owner choice, 4 Dec 2026):** nothing expires until the node has run 24 hours since it started, so apps can fetch what arrived before a long power-off. It is counted on the monotonic clock in memory.
  - Each pass sends `inbox_app_messages_expired` (`channel`, `count`) and raises status `app_messages_expired`. The app sees `expired` in its `inbox` reply.
  - A revoked app's messages are kept until they expire.
- **Uninstalled app:** `pathweft inbox --socket S --channel C forget-app` (control request `inbox_forget_app` with `channel`) deletes all of that channel's messages at once, leaving markers.
  - On Android, `PackageRemovedReceiver` handles the system's "package fully removed" broadcast. It saves the name in a small pending list first, then deletes that name's messages if the network is running; otherwise the delete runs at the next network start. A name leaves the list only after the node confirms. Pathweft never treats a failed package lookup as an uninstall.
  - Since D-16 (4 Dec 2026) an uninstall also cancels the app's waiting outbox entries through a second saved list; it is JVM-tested only, not yet run on a device.
  - On the Android 17 emulator (twice): the messages were deleted when the app was uninstalled with the network running, with it stopped (at the next start) and after Pathweft's process was killed (a new process saved the name). They were also deleted when Pathweft had been force-stopped, which was not expected.
- **Limits:**
  - Any pinned contact can send messages tagged with any app name, even apps never installed here, and so fill the 48 app places using three names. The owner kept this on 4 Dec 2026 so that a message for an app installed later is waiting: the own places stay free, the junk expires after 7 days, and the `shares` list shows which names fill the places.
  - A node restarted more often than once a day never expires app messages. Such an app's share can then stay full until the app forgets its messages.
  - A clock that jumps forward after the start grace can expire app messages early.
  - The `expired` count is lost when the node restarts.
  - Android reports an uninstall only for apps Pathweft can see. Pathweft declares no package queries, so it sees an app only after that app has called it. On the emulator (twice) an app that never called Pathweft, and an app uninstalled right after a phone restart before it called Pathweft again, were not reported: their messages stay until they expire after 7 days, or until the person deletes them on the App access screen. The owner accepted this for now on 4 Dec 2026 (D-15); the app SDK (E-17) will have each Pathweft app declare an intent filter that Pathweft queries, so Android reports every Pathweft app.
  - The 16 own places assume the forgotten markers are of the usual size. 1024 markers that each carry many re-encryption labels (up to about 1.2 KB each) can still fill the file first.
- **File format:** unchanged. Shares are counted from the saved records, the start grace and the counts are kept in memory, and expiry only removes records or re-stamps an arrival time.

## Principle: platform versus app (owner, 18 November 2026)

Pathweft is the platform; chat and other apps are built on it, by us or by anyone. **Pathweft provides mechanism and honest information; apps decide the user experience.** Pathweft does not refuse or hide things just because they would be slow, and does not decide what users are told. The exception is **protecting shared resources**: a large transfer on a shared slow radio (LoRa, Thread) slows everyone nearby, so Pathweft paces it (the relay-limits decision) rather than letting one app jam the air.

## Decided

1. **App channels now, app identities later.** A message carries an app name (for example `org.example.chat`) and Pathweft delivers it only to that app on the recipient's device, like ports with readable names. The app name travels inside the end-to-end encryption, so relays cannot see which app is used. People keep one identity and one contact list. Services that need their own public address (for example a noticeboard on the Pi) can get their own identity later, mirroring "personal devices anonymous, infrastructure public".

2. **You approve each app, inside the Pathweft app.** An app can only *request* access. The request appears in the Pathweft app (with a notification on Android); the person reviews it there and grants permissions there. Because approval is shown only by Pathweft, another app cannot fake an "Allow?" prompt. Until approved, the app gets nothing. Default permissions are minimal: send and receive on its own channel, and only the contacts the person picks for it. Seeing the whole contact list or messaging non-contacts each need a separate, explicit grant. The Pathweft app lists every connected app and can change or revoke access at any time. Same flow on computers. No central gatekeeper.

3. **App identity check.** Android: Pathweft relies on the system's verified identity of the calling app (package and signing certificate). Computers: each approved program receives a secret pass when the person approves it. Limit: on a desktop, malware running as the same user could steal that pass; this is a general desktop limit and is documented.
4. **Closed apps: hold and wake.** Pathweft stores an incoming message for an app that is not running (encrypted, in the saved inbox), hands it over when the app opens, and can wake the app so it shows a notification immediately (on Android without Google Play Services). Each app has a storage limit; undelivered messages expire (decided; not built). Waking is a separate permission (an app can receive without being allowed to wake). The delivery receipt is sent once Pathweft has safely stored the message.

5. **Size: larger items now, live connections later.** Pathweft splits larger items (up to a few megabytes at first) into pieces, sends them with recovery for lost pieces, and reassembles them. Apps receive **path information** (link types on the path, rough speed, estimated transfer time, whether a slow radio is involved) and decide what to do and tell the user. Pathweft paces large transfers on shared slow radios for fairness but does not refuse them. Live connections (voice/video streams) come later, offered wherever the path can actually carry them.

6. **Groups, in order (decided 18 November 2026).** First **announcement channels** (called feeds in code; [spec](feeds-spec.md)): one admin (initially the owner), every post signed by the admin, anyone may read. Then **private groups**: roles, and a signed membership log. The first version sends sealed copies to each member, with no shared group key (see [groups](groups.md), decision 1; a shared key may be added later for large groups; [research notes](research/research-groups.md)). Later: forward-secret encryption for small sensitive groups, open discussion channels, and encrypted "blind" storage on the backbone. Signing keys are a new building block that both need.

7. **Groups through the app interface (decided 1 December 2026, D-6).** A group belongs to the app that created it, and only that app sees it; the Pathweft app lists every group. Joining a group and accepting a member's changed key are confirmed only in the Pathweft app, never by the group's app alone. Groups need their own **groups** permission (the first piece, a read-only `group_status` on the desktop, was built on 7 December 2026 as D-39; see [Group status for apps](#group-status-for-apps-d-39)). An app adds only its granted contacts, up to 32 contacts per grant (D-17). Personal blocking is one list in Pathweft, applied before any app sees a message. Details: [groups](groups.md) decisions 11 to 13.

8. **Storage, expiry, wake, reach and the SDK (decided 1 December 2026, D-7).** Starting values, to be revisited when large items (decision 5) and groups arrive.
   - **Storage** (built 4 Dec 2026, E-15 part 1, with a 768 KiB total for all apps): each app may hold at most 16 messages and 512 KiB of the inbox, and 16 places are always kept for the person's own messages, so apps together use at most 48 of the 64. When an app's share is full, a new message for it is refused without a receipt (the sender keeps retrying within its lifetime) and the Pathweft app says that app is full (Android screen built 4 Dec 2026, E-15 part 2). Nothing already receipted is dropped to make room.
   - **Expiry** (built 4 Dec 2026 in the node, with a 24-hour grace after each start, and the Android uninstall hook the same day, with the limits under [app shares and expiry](#app-shares-and-expiry-e-15)): an app's messages are deleted 7 days after arrival, read or not, and both the person and the app are told how many. The sender was told they were delivered; the app keeps its own copy of anything it needs longer. A revoked app's messages are kept until they expire, so approving it again gets them back; an uninstalled app's messages are deleted at once. (Its waiting outbox entries are cancelled in both cases, D-16; those are not given back.)
   - **Wake:** a signal with no message content; the app then fetches through its grant. At most one wake per app per minute, never for a blocked sender's messages, and no wake on desktop in version 1. The Android mechanism (without Google Play Services) is proven on the emulator before anything is built on it (E-8).
   - **Reach (built 4 Dec 2026, E-16):** apps choose lifetime (1 second to 7 days, default 24 hours) and hops (1 to 8, default 8) per message through `queue`; relay owners may shorten them. The person sets no per-app ceiling on lifetime or hops in version 1. Outbox places are limited (D-16, 4 Dec 2026): at most 8 entries per app and 24 for all apps, finished entries removed after 24 hours, apps can cancel and forget their own entries, and a revoke or uninstall cancels an app's waiting entries (see [Limits of the outbox](#limits-of-the-outbox-d-16)). Immediate `send` stays unchanged (3-second deadline). Open limits: no automatic mailbox deposit for apps yet, `< 8` hops is enforced on manual routes only (discovered paths still use the 8-hop discovery bound), and the Android provider changes are JVM-tested only.
   - **SDK:** the app requests become a documented, versioned protocol. `access_status` reports the protocol version and the features the node supports. Within a major version, changes only add: an app checks a feature before using it, and nothing it already uses changes meaning or disappears. Written down in [app-protocol](app-protocol.md) (4 Dec 2026, E-17 part 1: `access_status` now reports `protocol_version` 1, `protocol_status` `preview` and `features`). Thin libraries sit on top (not built yet): a Kotlin library wrapping the Android provider calls, and the CLI and Rust client on the desktop. The SDK is labelled preview until groups (E-7) and wake (E-8) are in, and is then declared stable as version 1 (E-17). Publishing it is a separate owner decision.

## Open questions

None for the app interface. Limiting reach by area stays parked (later stages in [PENDING](../PENDING.md)). Group moderation and blocking were decided on 1 December 2026 ([groups](groups.md) decisions 11 and 12).
