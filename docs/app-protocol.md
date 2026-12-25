# App protocol (version 1, preview)

**What this is.** The complete list of requests that another app can make to Pathweft, on a computer and on Android. It describes what the code does today (15 December 2026). It is the base of the app SDK (E-17, owner decision D-7 of 1 December 2026). Why apps are approved one by one and what they may do is in [app-interface](app-interface.md).

**Status: preview.** The protocol is labelled **preview** until groups (E-7) and wake (E-8) are built. It is then declared **stable** and stays version 1. While it is preview, the rules in [Compatibility rules](#compatibility-rules) are already followed, but the owner may still change anything before the declaration. No library for apps is published yet (the Kotlin library and the Rust client library are part 2 of E-17).

Words used here:

- **Node**: the Pathweft program that stores, sends and receives messages. The desktop runs it as `pathweft node`. Android runs it inside the Pathweft app.
- **App**: any other program that asks the node for something.
- **Channel**: the app's name for its messages, such as `org.example.chat`. Up to 64 ASCII bytes. It is dot-separated; each part starts with a lowercase letter and holds lowercase letters, digits and underscores; there is at least one dot.
- **Node ID**: a contact's address: 64 hexadecimal characters. A desktop node accepts upper and lower case and refuses all zeros. Android checks a `source` for 64 lowercase hex characters, and passes `to` on to the node unchanged.
- **Grant**: what the owner allowed one app: its channel and a list of pinned contacts (up to 32). An empty list is allowed and means no contacts.
- **Feature**: a short name for a group of operations that this node supports (see [Features](#features)).

## The two ways to call

| | Desktop app socket | Android provider |
|---|---|---|
| Where | A Unix socket at the control socket's path plus `.app`, which exists only when the node runs with `--app-access` | `ContentResolver.call` on `content://com.pathweft.app.apps` |
| How the app is known | A **pass**: 64 hex characters that the node gave the app at `request_access` | Android's verified caller: package name and signing certificate. The package name is the channel |
| One request | One length-prefixed JSON frame per connection. The length is 4 bytes, unsigned, big-endian, from 1 to 32768. The reply uses the same framing | A `Bundle` of fields, with the method name as the method and a **null** argument (any other argument is refused) |
| The command | The `command` field of the JSON | The method name |
| Reply | JSON with `ok`, and `result` or `error` | A `Bundle` with one string, `result`, that holds the same JSON |
| Time limits | The node waits 2 seconds to read the request and 2 seconds to write the reply | The provider waits 6 seconds for the node, then answers "Pathweft app request timed out" |
| Busy | At most 8 requests run at once. A ninth connection gets no answer and is closed | At most 4 requests run at once. A fifth gets "Pathweft is busy. Try again." |

Both sides refuse what they do not know. A desktop node refuses any request with a field it does not know or a command it does not know. The Android provider refuses a method or field it does not know, and a request with a missing field. This is why [new fields need a feature check](#how-a-feature-name-is-added).

### The reply

Every reply is a JSON object:

- Success: `{"ok": true, "result": { ... }}`.
- Failure: `{"ok": false, "error": "text"}`.

The `error` text is for people. **Its wording is not part of the protocol and may change while the protocol is preview.** An app should look at `ok` and show the text, not compare it. The errors below are listed so that you know what to expect.

### Passes and grants

**On the desktop.** The owner starts the node with `--app-access`, then:

1. The app sends `request_access` with its channel. The node saves a pending request and answers with `request_id` and the `pass`. The app keeps the pass private. (The CLI saves it to a file that only the owner can read.)
2. The owner sees the pending request in `pathweft apps list`, checks the `request_id` and approves it with chosen contacts. The owner can approve again with a full replacement list, or revoke.
3. From then on the app sends the `pass` with every request. The node checks it each time. A pass that is pending, revoked or unknown is refused.

Rules: the registry holds up to 16 requests, pending and approved together. One channel can hold one approved pass at a time, and each approved pass has up to 32 distinct contacts, not including the node itself. There is no check for a repeated `request_access` for the same channel: each call makes a new pending request and uses one of the 16 places. A lost pass cannot be recovered: the owner revokes the request and the app asks again.

A desktop program that runs as the same user can reach the owner socket or copy a pass, so the pass does not protect against hostile software running as that user ([app-interface](app-interface.md#approve-a-desktop-app)).

**On Android.** The app calls `request_access`. The first time, Pathweft saves a pending request and tells the owner (a notification, when notifications are allowed). The owner approves inside Pathweft. The grant is tied to the exact signing certificates and the current installation, so reinstalling or changing the signing key needs a new request. The registry holds up to 16 apps. An app that shares its user ID with another, or that has an unsupported package name, is refused. No pass is used.

**What a grant allows.** An approved app can do the operations in this document, nothing more:

- It acts only in its own channel. It cannot see the owner's untagged messages or another app's.
- For one-to-one messages it sends and queues only to contacts in its grant. It lists only outbox entries addressed to those contacts, and only inbox messages from those contacts.
- It cannot change routing, grant permissions or read another app's data.
- The node checks the grant when the request arrives. Revoking blocks new requests; an immediate send already allowed can finish. A queue that saves before revoke is included in the cancellation. On Android a new approval must wait for that cancellation before it can queue again. Group reads check permission again before returning. Group writes check it when they commit on the desktop. On Android a group write that is already running can finish, but its answer is withheld.

The **wake** permission of [decision 8](app-interface.md#decided) is not built. On desktop and Android the owner can separately grant **Groups**. It covers [group status](app-interface.md#group-status-for-apps-d-39) and the creation, invitation, message and delivery operations below ([desktop](app-interface.md#desktop-group-history-and-delivery), [Android](app-interface.md#group-operations-on-android-15-december-2026)), for the app's own channel. Existing groups require current membership. They are the feature `groups`. The [built-in Android chat](app-interface.md#built-in-android-chat-15-december-2026) also uses a private host operation outside this preview protocol.

| Group operation | Fields (the desktop adds `pass`) | Result |
|---|---|---|
| `group_status` | optional `start` | `groups`: `group`, `name`, `owner_is_member` and `key_approval_needed` for each of the app's groups; `next_start` |
| `group_create` | `name` | `group`: ID of the new group in the app's channel |
| `group_add` | `group`, `contact` | `invited: true` after saving an invitation to a granted pinned contact; requires admin authority. The contact joins only after owner consent. Up to four can wait in one group, one per contact (E-74). |
| `group_messages` | `group`, optional `start` | `messages`, `next_start` |
| `group_message_read` | `group`, `message_id` | One visible chat row or a retraction placeholder |
| `group_outbox` | `group`, optional `start` | Text-free `records`, `next_start` |
| `group_send` | `group`, `text`, optional `lifetime_ms`, `hops` | [Queue result](app-interface.md#sending-and-managing-a-desktop-group-message) including `msg_id` on success |
| `group_retract` | `group`, `target_msg_id`, optional `lifetime_ms`, `hops` | Same queue result for a signed retraction by the author or an admin |
| `group_message_forget` | `group`, `message_id` | `forgotten: true` after erasing local text and stopping retries; no retraction sent |
| `group_outbox_cancel` | `group`, `message_id` | `cancelled`: number of never-written copies stopped |
| `group_outbox_forget` | `group`, `message_id` | `forgotten: true` after removing the delivery record only |

A desktop page holds up to 4 rows. On Android a page of `group_messages` holds up to 32. `start` defaults to 0, the newest page. Pass `next_start` for older rows until it is `null`. Offsets refer to the live list. If `group_messages` reports that history changed, restart at 0. Neither the signed channel nor the permission can be supplied by the caller.

Since 17 December 2026 (E-72, owner decision D-66; a change while the protocol is preview) the rows of `group_messages` are in the order of writing, not in the order they arrived: a message never stands above one it had seen, one author's messages go by `seq`, and the rest go as they arrived, a message fetched later just above the first message that had seen it. The fields and the paging are unchanged; every page is a slice of one order ([app interface](app-interface.md#desktop-group-history-and-delivery)). An app that kept rows by arrival should match them by `message_id` and take the order of each new read.

### Permission needed

| Level | Meaning |
|---|---|
| **None** | Works for any caller, even before approval |
| **Approved** | Needs an approved grant (an approved pass on the desktop, an approved app on Android). A pending or unknown caller is refused |

## Operations

Fields marked **required** must be present. An operation refuses a field not listed for it. On Android, a field with the wrong type is refused.

Summary:

| Operation | Desktop | Android | Permission | Feature |
|---|---|---|---|---|
| `request_access` | yes | yes | None | (always there) |
| `access_status` | yes | yes | None | (always there) |
| `contacts` | no | yes | Approved | `contacts` |
| `send` | yes | yes | Approved | `send` |
| `queue` | yes | yes | Approved | `queue` |
| `outbox` | yes | yes | Approved | `queue` |
| `outbox_cancel` | yes | yes | Approved | `outbox_cancel` |
| `outbox_forget` | yes | yes | Approved | `outbox_forget` |
| `inbox` | yes | yes | Approved | `inbox` |
| `inbox_read` | yes | yes | Approved | `inbox` |
| `inbox_forget` | yes | yes | Approved | `inbox` |
| the `group_` operations [above](#passes-and-grants) | yes | yes | Approved, and the Groups permission | `groups` |

### Errors that any operation can return

| Where | Error text (today) | When |
|---|---|---|
| Desktop | `invalid or incomplete app request` | The frame is not valid JSON, is empty or too large, is not finished within 2 seconds, names an unknown command, or has a missing, unknown or wrongly typed field (including a pass that is not 64 hex characters, a node ID that is not valid, or a channel that is not valid) |
| Desktop | `app pass is invalid or access is not approved` | The pass is unknown, revoked or still pending (`Approved` operations) |
| Desktop | `app registry storage failed; restart ...` | The node could not save the app list; it needs a restart |
| Android | `Pathweft is busy. Try again.` | Four requests are already running |
| Android | `Pathweft could not verify the calling app` | The caller's package, user ID or certificate could not be verified |
| Android | `Unexpected app request argument` | The argument was not null |
| Android | `Unknown app operation` | The method is not in this document |
| Android | `Invalid app request fields` | A required field is missing or an unknown field is present |
| Android | `Invalid app request field` | A field is null or has the wrong type (see each operation) |
| Android | `App request field is too long` | A text field is longer than 512 UTF-8 bytes |
| Android | `App access is not approved` | An `Approved` operation from an app that is not approved (also checked again when the request reaches the node's worker, so it honours a revoke that came meanwhile) |
| Android | `App access storage failed. Restart Pathweft and try again.` | Pathweft could not save the app list |
| Android | `node is stopped` | The owner has not started the network. `request_access`, `access_status` and `contacts` still work |
| Android | `Pathweft app request timed out` | The node did not answer within 6 seconds |
| Android | `invalid scoped app request ...` (followed by the reason) | The node refused a field the provider passed on, such as a `to` that is not a valid node ID |

### `request_access`

Asks the owner for access.

- **Fields:** desktop: `channel` (required, a valid channel name). Android: none.
- **Permission:** None.
- **Desktop answer:** `{"request_id": "<uuid>", "pass": "<64 hex>"}`. The access is pending. The pass is shown only here.
- **Android answer:** the same as `access_status` (below): the status and the protocol fields. The owner is told only the first time (a repeat for an app already in the list changes nothing).
- **Errors:** desktop: `app registry is full` (16 requests); Android: `Pathweft's app request list is full`, plus the common errors above.

### `access_status`

Says what the caller can do now, and what the node supports. An app calls it first.

- **Fields:** desktop: `pass` (optional, the 64 hex pass; without it, or with a pass the node does not know, the status is `none`). Android: none.
- **Permission:** None. It works before approval, and on Android while the network is stopped.
- **Answer (both):**

```json
{
  "status": "none | pending | approved",
  "protocol_version": 1,
  "protocol_status": "preview",
  "features": ["send", "queue", "outbox_cancel", "outbox_forget", "inbox", "groups", "contacts"]
}
```

  - `status`: `none` (no request, or an unknown pass), `pending` (waiting for the owner) or `approved`. An approved app with no contacts is still `approved`.
  - `protocol_version`: the major version, a whole number. `1` today.
  - `protocol_status`: `preview` or `stable`. `preview` today.
  - `features`: the feature names this node supports (the desktop list has no `contacts`). See [Features](#features).
- **Errors:** the common errors only (desktop: the registry failure).

Before 4 December 2026 the desktop socket had no `access_status`, and the Android answer held only `status`. An older node answers an app's `access_status` as described under [An older node](#an-older-node).

### `contacts` (Android only)

Lists the contacts the owner approved for this app.

- **Fields:** none.
- **Permission:** Approved.
- **Answer:** `{"contacts": ["<node id>", ...]}`, possibly empty.
- **Errors:** `App access is not approved`, plus the common errors.
- **Desktop:** there is no such request. The owner sees the grant with `pathweft apps list`, and an app that needs a contact's node ID gets it from the owner or the contact.

### `send`

Sends one text now and waits for the recipient's receipt, for at most 3 seconds. Nothing is saved if it fails.

- **Fields:**
  - `to` (required): the recipient's node ID. It must be in the grant.
  - `message` (required): the text, 1 to 512 UTF-8 bytes. On Android a longer text gives `App request field is too long`; an empty text goes to the node, which answers `message must contain 1 to 512 UTF-8 bytes`.
- **Permission:** Approved.
- **Answer:** `{"status": "delivered", "message_id": "<uuid>", "recipient": "<node id>", "receipt_id": "<uuid>"}`. With forward secrecy on, it may also have `first_flight` (`hello` or `fallback`). Treat unknown fields as a possible addition.
- **Errors:** `recipient is outside the app grant`; `recipient has no pinned contact key` (the owner removed the contact after granting it); `pending-send limit reached`; `delivery not confirmed before timeout` (no receipt in 3 seconds, which includes a recipient whose app share is full); `next hop unavailable before send deadline` (no way to reach the contact in time); `message must contain 1 to 512 UTF-8 bytes`; other errors from the send path, such as a forward-secrecy refusal. The app may send again; it never retries by itself.

### `queue`

Saves a text in the node's outbox (its saved waiting list) so that it is delivered later, when the contact can be reached. It returns at once.

- **Fields:**
  - `to` (required) and `message` (required): as for `send`.
  - `lifetime_ms` (optional): how long the node keeps trying, a whole number from `1000` (1 second) to `604800000` (7 days). Default `86400000` (24 hours). On Android it must be a `Long` or `Int`.
  - `hops` (optional): the most handoffs between devices, a whole number from `1` to `8`. Default `8`. On Android it must be an `Int` or `Long`. A number below 8 is enforced on manual routes and direct links only (discovered paths use the 8-hop bound of [discovery](discovery-spec.md)).
- **Permission:** Approved.
- **Answer:** the entry: `message_id`, `recipient`, `state`, `created_at_ms`, `expires_at_ms`, `hops`, `attempts`, `last_attempt_ms`, `last_error`, `receipt_id`, `receipt_queries`, `last_query_error`, `redeliveries`, `last_redelivery_error`. `state` is `queued`, `in_flight`, `unconfirmed`, `delivered`, `expired` or `cancelled`. Times are milliseconds since 1 January 1970 on the device clock.
- **Errors:** `recipient is outside the app grant`; `lifetime_ms must be 1000..604800000`; `hops must be 1..8`; `message must contain 1 to 512 UTF-8 bytes`; `recipient has no pinned contact key`; `outbox full; forget terminal entries first` (no place is available to this app, including when the shared limit is reached); `this app already has 8 saved sends in the outbox ...` (the app's cap); `outbox exceeds size limit`; `outbox storage failed; restart ...` (the node could not save the outbox; it needs a restart). A refusal for a cap saves nothing and uses no forward-secrecy message number. The limits are explained in [Limits of the outbox](app-interface.md#limits-of-the-outbox-d-16).
- **After a revoke or uninstall:** the node cancels the app's waiting entries ([D-16](app-interface.md#limits-of-the-outbox-d-16)).

### `outbox`

Lists this app's own queued sends.

- **Fields:** none.
- **Permission:** Approved.
- **Answer:** `{"entries": [ ... ]}`, each entry as in the `queue` answer, without the message text. It lists only entries of this app's channel that are addressed to a contact in the grant now. (An entry for a contact the owner later removed from the grant is not listed, but it still holds one of the app's 8 places until it finishes and is removed.)
- **Errors:** the common errors only.

### `outbox_cancel`

Cancels one of this app's own sends that has not been sent yet.

- **Fields:** `message_id` (required, a UUID in text form; on Android it is a string of at most 512 bytes that the node parses).
- **Permission:** Approved.
- **Answer:** the entry, with `state` `cancelled`. It stays in the outbox until the app forgets it, or until 24 hours after, and keeps its place until then.
- **Errors:** `unknown outbox message` (no such id, an entry of another app and an owner entry all give exactly this text, so an app learns nothing about other entries); `only unsent queued messages can be cancelled` (the entry is in flight, unconfirmed, delivered, expired or cancelled); `outbox storage failed; restart ...` (the node could not save the outbox; it needs a restart).

### `outbox_forget`

Removes one of this app's own entries that is not waiting or in flight. This gives its place back.

- **Fields:** `message_id` (required, as above).
- **Permission:** Approved.
- **Answer:** `{"forgotten": "<uuid>"}`.
- **Errors:** `unknown outbox message` (as for cancel); `cancel unsent messages before forgetting; in-flight messages must settle first` (the entry is `queued` or `in_flight`); `outbox storage failed; restart ...` (the node could not save the outbox; it needs a restart).

### `inbox`

Lists the retained messages that contacts in the grant sent to this app's channel.

- **Fields:** none.
- **Permission:** Approved.
- **Answer:**

```json
{
  "entries": [
    {"message_id": "<uuid>", "source": "<sender node id>",
     "received_at_ms": 1700000000000, "channel": "org.example.chat"}
  ],
  "expired": 0
}
```

  - Each entry has no text; use `inbox_read` for that. `plain_after_secure` (`true`) appears on a message sent as plain text by a contact whose earlier messages used forward secrecy. `channel` is the app's own channel.
  - `expired` is how many of this app's messages the node deleted for age (7 days) since the node started. It is kept in memory, so a node restart sets it back to 0.
  - It lists only messages from contacts that are in the grant and still pinned.
- **Errors:** the common errors only.

### `inbox_read`

Reads one retained message. The message stays; the app decides when to forget it.

- **Fields:**
  - `message_id` (required, a UUID).
  - `source` (optional, the sender's node ID): needed only when two senders used the same `message_id`. On Android it must be 64 lowercase hex characters.
- **Permission:** Approved.
- **Answer:** the entry as in `inbox`, with `text`.
- **Errors:** `unknown retained message` (no such message in this app's scope, including one from a contact outside the grant); `two senders used this message id; name the sender (source)`; `inbox contains a non-text payload`; `inbox storage failed; restart ...`.

### `inbox_forget`

Removes one retained message. A later copy of it is not stored again.

- **Fields:** `message_id` (required), `source` (optional): as for `inbox_read`.
- **Permission:** Approved.
- **Answer:** `{"forgotten": "<uuid>"}`.
- **Errors:** `unknown retained message`; `two senders used this message id; name the sender (source)`; `inbox storage failed; restart ...`.

## Features

`access_status` lists the features the node supports. A feature is one group of operations (and the fields they accept). An app checks for the feature before it uses the operation.

| Feature | Desktop | Android | Operations it covers |
|---|---|---|---|
| `send` | yes | yes | `send` |
| `queue` | yes | yes | `queue`, `outbox` |
| `outbox_cancel` | yes | yes | `outbox_cancel` |
| `outbox_forget` | yes | yes | `outbox_forget` |
| `inbox` | yes | yes | `inbox`, `inbox_read`, `inbox_forget` |
| `groups` | yes | yes | `group_status`, `group_create`, `group_add`, `group_messages`, `group_message_read`, `group_send`, `group_retract`, `group_message_forget`, `group_outbox`, `group_outbox_cancel`, `group_outbox_forget` |
| `contacts` | no | yes | `contacts` |

`request_access` and `access_status` have no feature: every version has them, so an app can always ask. A feature name is lowercase letters, digits and underscores, and starts with a letter. The node lists the features in a fixed order, but an app must not rely on the order.

A feature in the list does not mean the call will work: it also needs approval, a running network and room in the limits. The list says only that the node knows the operation.

`groups` also needs the owner's separate Groups permission. `access_status` does not show that permission (owner decision D-40). An app finds out by asking for `group_status`, which is refused while Groups is off.

Replies that already carry extra fields (such as `expired` in `inbox`) are part of version 1 as they stand today.

## Compatibility rules

These rules are the owner's decision of 1 December 2026 (D-7).

1. **The version.** `protocol_version` is the major version. It is `1` today. It changes only if the protocol is broken on purpose, which the owner does not plan.
2. **Within a major version, changes only add.** A new version 1 node may add operations, optional fields in requests, fields in replies and feature names. Nothing an app already uses changes its meaning or goes away. This includes the fields, the limits' meaning, the states and the status values listed here. (Loosening a limit, such as a larger maximum, is an addition; tightening one is not allowed.)
3. **An app checks a feature before it uses something new.** The node refuses fields it does not know, so an app must not send a newer field or call a newer operation to a node that does not list its feature.
4. **An app ignores what it does not know.** An app must accept extra fields in a reply, extra feature names and extra states it has no use for.
5. **Errors are text.** The wording can change (see [The reply](#the-reply)). Stable error codes are not part of version 1.
6. **Preview.** While `protocol_status` is `preview`, the owner may still make a change that breaks these rules, until the stable declaration. Once it says `stable`, the rules bind without exception for version 1.

### How a feature name is added

When a change adds anything an app could notice (an operation, a request field, a state or a limit's meaning):

1. Choose a short name in lowercase with underscores that names the group of operations, not the version (for example `wake`, not `wake_v2`). Check that it is not in use.
2. Add it to the feature list of every transport that supports it: on the desktop, the `APP_FEATURES` list in `crates/pathweft-node/src/apps.rs`; on Android, `FEATURES` in `AppAccessProtocol` (and `featureMethods` there).
3. Add it to the table above and describe the new fields in the operation's section, saying which feature they need.
4. Add tests that the name is in `access_status` and that a node without it refuses the new request. `crates/pathweft-cli/tests/app_status_cli.rs` lists the desktop names one by one; add it there too.
5. An addition that is only a new optional reply field needs no feature name, but it must be documented here.

Tests keep the lists honest: a Rust test compares the desktop list with this table and with the Android list, and Kotlin tests check that every Android operation belongs to the base set or to one feature.

### An older node

A node from before 4 December 2026 does not know this protocol version:

- On Android, `access_status` still works. Its answer has `status` and none of the protocol fields. An app treats missing `protocol_version` as "older than the protocol statement" and uses only the operations it knew then (`request_access`, `access_status`, `contacts`, `send`, `inbox`, `inbox_read`, `inbox_forget`; the others arrived on 4 December 2026 and a node older than that refuses them).
- On the desktop, `access_status` is an unknown command, so the node answers `invalid or incomplete app request`. An app can treat that answer as an older node.

A node from before 15 December 2026 does not list `groups`. Since 7 December it can know `group_status` without saying so. An app treats a missing `groups` as "no group operations".

## Limits and notes about today's protocol

- Text is at most 512 UTF-8 bytes. A request frame on the desktop is at most 32 KiB.
- An approved grant has up to 32 contacts, and 16 requests or apps are kept in the registry.
- The outbox allows 8 entries for each app and 24 for all apps; the inbox keeps up to 16 messages and 512 KiB for each app and 48 messages and 768 KiB for all apps ([app shares](app-interface.md#app-shares-and-expiry-e-15)). Messages expire after 7 days.
- A text that goes to an app's share when it is full is refused by the recipient without a receipt. The sender sees this as a timeout for `send`, or keeps retrying for `queue`.
- The owner must start the network on Android for every operation except `request_access`, `access_status` and `contacts`. On the desktop, the node must be running for any request.
- `contacts`, the Android answer of `request_access`, and the form of the desktop `request_access` answer differ between the two transports, as set out above. A library hides these differences; the protocol keeps them for now.

Test status (4 December 2026): the node, the CLI and the Android bridge are tested on the Mac and the Android fields on the JVM. The Android provider has not run these requests on an emulator or phone since the protocol fields were added.
