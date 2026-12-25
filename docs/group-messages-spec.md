# Private group messages — specification

> **Status, 15 December 2026:** Signed messages and live delivery are built. For the current recovery rules and tests see [step 4a](#as-built-step-4a) and [steps 4b–4d](#as-built-steps-4b-to-4d). These notes supersede the original design below.
> The integrated recovery code has had independent code review and workstation tests. Step 6 has [desktop group messages and delivery controls](app-interface.md#desktop-group-history-and-delivery) and 32-contact grants. Phone verification, group mailbox delivery and further app operations are still pending.

**What this is.** The technical specification for how members of a private Pathweft group send text messages, confirm delivery, catch up after being offline, retract messages, hide messages from blocked people, and use groups safely through other apps. Plain-language decisions live in [groups.md](groups.md) and [app-interface.md](app-interface.md). Who belongs to a group and who is an admin are defined separately in the [membership log spec](groups-membership-spec.md).

---

## Decisions this specification builds on

Every rule in this specification traces back to recorded Pathweft decisions:

| Topic | Source and decision | Rule carried into this spec |
|---|---|---|
| Delivery model | [groups.md](groups.md) Decision 1 (19 Nov 2026) | A group message travels as one end-to-end encrypted copy per member over existing 1-to-1 private-message machinery; groups cap at 25 members (`MAX_MEMBERS = 25`); Pathweft tells apps the fan-out cost. |
| Membership & roles | [groups.md](groups.md) Decision 2 (19 Nov 2026); [groups-membership-spec.md](groups-membership-spec.md) §12 O1–O13 (20 Nov & 1 Dec 2026, PENDING D-5) | Two base roles (`admin`, `member`), stored in a separate signed membership graph (`membership.json`) that this spec queries read-only. |
| Joining & changed keys | [groups.md](groups.md) Decision 3 (19 Nov 2026); [groups-membership-spec.md](groups-membership-spec.md) §8, O6 (1 Dec 2026) | Group-introduced keys apply only inside that group. A member's changed key stays `pending` (no group messages sent to it) until confirmed in Pathweft or verified as a full contact. |
| History & removal | [groups.md](groups.md) Decision 4 (19 Nov 2026) | Newcomers receive only messages sent after they were added (no automatic pre-join history from Pathweft). Removal protects only future messages after members learn of it. |
| Ordering & catch-up | [groups.md](groups.md) Decision 5 (19 Nov 2026); [groups-membership-spec.md](groups-membership-spec.md) §7, O9 (20 Nov 2026) | Signed per-author sequence numbers plus short fingerprints of latest seen messages detect order and gaps; members pull missing messages from each other (even past the 7-day mailbox limit); every message carries `log_tips` from the separate membership log; no leader; unrecoverable gaps are reported honestly. |
| Forward secrecy | [groups.md](groups.md) Decisions 6, 8, 9, 10 (19 Nov 2026); [forward-secrecy-spec.md](forward-secrecy-spec.md) ("Groups") | Each pair of members uses a pairwise Double Ratchet (`Secure`) when `forward_secrecy` is enabled (on by default, including Android, since E-42). Delivery receipts carry fresh keys. Apps warn users during the initial un-replied window. |
| Two-key identity & signatures | [groups.md](groups.md) Decision 7 (19 Nov 2026); [identity-v2-spec.md](identity-v2-spec.md) | Every identity has an X25519 encryption key and an Ed25519 signing key. Authors sign group messages once with Ed25519 so other members can verify forwarded catch-up copies. Seen fingerprints cover the signed message, not per-recipient ciphertexts. |
| Signed retract | [groups.md](groups.md) Decision 11 (1 Dec 2026, PENDING D-6 M1–M2) | No "delete for everyone." The author (for their own message) or any admin (for any message) can send a signed retract. Members stop handing retracted text out in catch-up and keep only a marker/stub so nobody sees a gap. No mute or moderator role in v1. |
| Personal blocking | [groups.md](groups.md) Decision 12 (1 Dec 2026, PENDING D-6 B1–B3) | One personal block list in Pathweft, checked before apps see anything. Inside a group, blocked members' messages are **hidden, not dropped** on the blocker's phone only (kept as markers/stubs so they are not re-fetched). The blocker's own messages still go to them. |
| Apps & groups | [groups.md](groups.md) Decision 13 & [app-interface.md](app-interface.md) Decision 7 (1 Dec 2026, PENDING D-6 A1–A3) | A group belongs to its creating app (`channel`); only that app sees its messages; Pathweft lists all groups. Invitations and key changes are confirmed only in Pathweft. A separate `groups` permission is required; apps add only granted contacts; non-contact members are group-only; per-grant contact limit rises from 16 to 32 when E-7 is built. |
| Group outbox record | [PROJECT_PLAN.md](../PROJECT_PLAN.md) D-11 K7 (1 Dec 2026); [PENDING.md](../PENDING.md) E-7 | A group message gets one outgoing record of its own that spawns per-member deliveries, so sending to 24 members does not consume 24 of the 64 1-to-1 outbox places. |
| Lifetime, hops & mailbox | [relays-and-storage.md](relays-and-storage.md) Decision 3 & D-9 (1 Dec 2026); [relay-mailbox-spec.md](relay-mailbox-spec.md) (E-20); [mailbox-invites-spec.md](mailbox-invites-spec.md) | Lifetimes 1 s–7 days (default 24 h); hops 1–8 (default 8). Relay caps: 16 labels/mailbox, 8 waiting/label, 32 waiting/mailbox, 128 waiting & 128 labels/relay; delivered markers do not count against deposit limits. |
| App shares, expiry & wake | [app-interface.md](app-interface.md) Decision 8 (1 Dec 2026, PENDING D-7; E-15 built 4 Dec 2026) | 1-to-1 app inbox shares (16 msgs / 512 KiB per app, 48 / 768 KiB total, 7-day expiry with 24 h start grace) remain separate from group storage. Background wake is content-free, ≤1/app/min, never for a blocked sender, none on desktop v1. SDK protocol changes are additive within a major version. |

---

## Plain-English glossary

Technical terms are explained the first time they appear in the text and summarized here for quick reference:

- **Sealed copy:** A message locked inside encryption so only one chosen recipient can open and read it.
- **Pairwise channel:** The private 1-to-1 encrypted link between two specific devices (Alice and Bob), using either Pathweft's standard `crypto_box` encryption or the Double Ratchet (`Secure`).
- **Signature (Ed25519):** A cryptographic stamp created with a sender's private signing key. Any group member who holds the sender's public key can check it to be sure the sender wrote those exact bytes and nobody altered them.
- **Hash / fingerprint (SHA-256):** A fixed-size mathematical summary computed from bytes. Any change to the input produces a completely different fingerprint.
- **Commitment and salt:** A cryptographic lock on text. The author mixes the message text with 16 random bytes (a **salt**) and computes its SHA-256 hash (the **commitment**). Later, if the text and salt are thrown away during a retract, nobody holding only the commitment can guess short messages like `"yes"` by trying every short word.
- **Causal order:** Ordering messages by "which message had the author already seen before writing this one," instead of trusting phone clocks that might be wrong.
- **DAG (directed acyclic graph):** A branching history web where each item points backward to earlier items it already saw, with no loops.
- **Tip:** A message or membership event at the leading edge of a device's history — nothing held locally points back to it yet.
- **Tombstone:** A small record kept after a message is retracted or forgotten so the device remembers it is gone and never asks peers to send it again.
- **Equivocation:** When a dishonest sender signs two different messages claiming the exact same sequence number.
- **Outbox / inbox:** Local durable files on a device that hold outgoing messages waiting for receipts (**outbox**) and received messages saved safely before acknowledging them (**inbox**).
- **Forward secrecy / Double Ratchet (`Secure`):** Encryption where each pairwise message uses a one-time key derived from the previous step and immediately deletes used keys, so stealing a phone later cannot unlock old recorded traffic.
- **Deposit label:** A random UUID shared with a contact so they can leave sealed offline copies at a recipient's mailbox relay without revealing the recipient's personal identity.
- **Associated data (AD):** Extra context (such as a group ID and message ID) bound into an encryption check so ciphertext cannot be copied from one record into another without failing verification.

---

## 1. Overview — How sending to a group works

Pathweft sends group messages by pairing a single **author-signed message** with **per-member encrypted deliveries**:

1. **Sign once.** When a member sends text to a group, their node builds one compact binary group message (`M || signature || salt || text`) and signs it once using their Ed25519 signing key ([groups.md](groups.md) Decision 7; [identity-v2-spec.md](identity-v2-spec.md)). Because the signature covers only the group message itself, any member who receives it can verify who wrote it even if they later receive a copy forwarded by a third member during catch-up.
2. **Save one group outbox record.** Instead of inserting 24 separate entries into the 64-slot 1-to-1 outbox, the node stores **one group message record** in a dedicated group outbox ([PROJECT_PLAN.md](../PROJECT_PLAN.md) D-11 K7). That single record spawns one per-member delivery row for each other currently accepted member in the resolved membership state (up to 24 deliveries for a 25-member group).
3. **Wrap each delivery in a pairwise encrypted box.** For each target member, Pathweft wraps the signed message bytes inside that pair's normal 1-to-1 encrypted envelope (`Secure` Double Ratchet if `forward_secrecy` is enabled and that member has shown they speak it, or standard `crypto_box` otherwise, per [groups.md](groups.md) Decisions 1, 6, 8, 10 and [forward-secrecy-spec.md](forward-secrecy-spec.md#groups)).
4. **Verify, save, and receipt.** Each recipient opens their pairwise box, checks the sender's membership authority at the message's cited membership view, checks the author's Ed25519 signature, saves the message durably to the group's message store, and returns a normal pairwise delivery receipt.
5. **Catch up from other members.** A member who was offline—even longer than the 7-day relay mailbox ceiling—spots missing fingerprints (`seen`) or sequence gaps when they next hear from any group member and pulls the missing signed messages directly from an online member ([groups.md](groups.md) Decision 5).

### Interaction with forward secrecy (`forward_secrecy`)

Each pair of group members keeps an independent Double Ratchet session ([forward-secrecy-spec.md](forward-secrecy-spec.md#groups)):
- When a newcomer accepts an invite, existing members and the newcomer queue pairwise `Hello` key offers to each other.
- Today's 1-to-1 outbox caps live `Hello` entries at 8 at a time and does not deposit `Hello`s into relay mailboxes ([forward-secrecy-spec.md](forward-secrecy-spec.md#node-integration-plan) Slice 2; [PENDING.md](../PENDING.md) E-2). For a 25-member group, `Hello`s therefore pace out in batches of 8, and any member who has not yet exchanged a `Hello` or reply receives a **fallback first flight** protected by their long-term X25519 key until their first delivery receipt (carrying their fresh ratchet key) returns ([groups.md](groups.md) Decision 8).
- Pathweft reports each member's session state (`secure`, `first_flight`, `plain`, or `strict_blocked`) to the owning app so the app can show the honest weak-window warning required by [groups.md](groups.md) Decisions 6, 8, and 9.

---

## 2. Signed message and retract format

All integers are big-endian (most significant byte first). `||` means byte concatenation. As in [feeds-spec.md](feeds-spec.md#post-wire-format) and [groups-membership-spec.md](groups-membership-spec.md#1-events-and-exact-encoding), **the exact bytes carried on the wire are hashed and signed; receivers must never re-encode JSON or fields before verifying**.

### Exact binary layout

Every group message or retract begins with a fixed-structure **signed header `M`**:

```text
M = version (u8 = 0x01)
 || kind (u8: 0x01 = message, 0x02 = retract)
 || group_id (32 bytes)
 || author (32 bytes, Identity v2 NodeId)
 || seq (u64, starts at 1)
 || n_seen (u8, 0..=MAX_SEEN)
 || seen (n_seen * 16 bytes, strictly ascending bytewise)
 || n_log_tips (u8, 1..=8)
 || log_tips (n_log_tips * 8 bytes, strictly ascending bytewise)
 || kind_header_body
```

Where `kind_header_body` depends on `kind`:

| `kind` | Meaning | `kind_header_body` (32 bytes) | Trailing payload after `signature` |
|---|---|---|---|
| `0x01` | Group message | `text_commit` (32 bytes) = `SHA-256("pathweft/group-msg-text/v1\0" \|\| salt \|\| text)` | `salt (16 bytes) \|\| text_len (u16) \|\| text (UTF-8, no NUL)` |
| `0x02` | Signed retract | `target_msg_id` (32 bytes, non-zero `msg_id` of the retracted message) | *(empty — 0 bytes)* |

### Identifiers and signature

Using [identity v2](identity-v2-spec.md) domain separation, the message ID covers `M` only (never the signature, matching [groups-membership-spec.md](groups-membership-spec.md#1-events-and-exact-encoding)):

```text
msg_id    = SHA-256(b"pathweft/group-msg-id/v1\0" || M)         (32 bytes)
msg_fp    = msg_id[0..16]                                        (first 16 bytes = 128-bit fingerprint)
signature = Identity::sign(b"pathweft/group-msg/v1", M)          (64 bytes; Identity::sign adds \0)
```

Full wire formats:
- **Message (`kind = 0x01`):** `wire = M || signature (64) || salt (16) || text_len (u16) || text (text_len bytes)`
- **Retract (`kind = 0x02`):** `wire = M || signature (64)`
- **Text-free retracted stub (`stub`):** `stub = M || signature (64)` (the signed prefix of a `kind = 0x01` message with `salt`, `text_len`, and `text` stripped away).

### Why `text_commit` and `salt` exist

Under [groups.md](groups.md) Decision 11, members must stop handing out retracted message text during catch-up while keeping enough of the record so nobody sees a missing message gap. If a phone kept only `msg_id`, a catching-up member could not verify who wrote the retracted message, which would let a malicious non-admin pretend to retract someone else's message. Conversely, if a phone only dropped the text without a random **salt**, an attacker holding the SHA-256 hash could guess short texts like `"yes"` or `"ok"` by hashing common phrases.

With `text_commit` and a fresh 16-byte random `salt` (generated by libsodium `randombytes_buf`):
- Once a message is retracted, members discard `salt` and `text` from catch-up and serve only `stub = M || signature` alongside the signed `retract`.
- Because `salt` is random and 128 bits long, `text_commit` leaks nothing about short text.
- Because `stub` still carries `M` and `signature`, any member catching up verifies `author`, `seq`, `seen`, `log_tips`, and `msg_id == target_msg_id` with full Ed25519 proof and preserves the causal graph with zero gaps.

### Strict decoding rules

Receivers drop any item (without sending a receipt) if any check fails:
- `version != 0x01`, or `kind` not in `{0x01, 0x02}`.
- `group_id == [0; 32]` or `author == [0; 32]`, or `group_id` does not match the expected group.
- `seq == 0`.
- `n_seen > MAX_SEEN` (`4`), or `seen` entries are not strictly ascending bytewise (which also forbids duplicate entries).
- `n_log_tips == 0` or `n_log_tips > 8`, or `log_tips` entries are not strictly ascending bytewise.
- For `kind = 0x01` full `wire`: `text_len == 0` or `text_len > MAX_GROUP_TEXT_BYTES` (`512`), `text` is invalid UTF-8 or contains NUL (`0x00`), trailing bytes exist, or `SHA-256("pathweft/group-msg-text/v1\0" || salt || text) != text_commit`.
- For `kind = 0x01` `stub` (allowed **only** inside a `retracted_stub` catch-up item): `M` + 64-byte `signature` must match the exact byte length with zero trailing bytes.
- For `kind = 0x02`: `target_msg_id == [0; 32]`, or trailing bytes exist past `signature`.
- Ed25519 verification of `signature` against `author`'s public identity fails.

### How honest authors choose `seq`, `seen`, and `log_tips`

- **`seq`:** Strictly increasing per `(group_id, author)`, starting at `1`. Before signing and releasing any message or retract, the node **durably persists `next_seq + 1`** (write, fsync, atomic rename, matching [feeds-spec.md](feeds-spec.md#publishing)). A crash may leave an unused sequence gap, never two legitimate messages with the same `seq`.
- **`seen`:** The 16-byte `msg_fp` fingerprints of the current tips of the local group message graph (verified messages, retracts, and hidden-message stubs that no other locally held item cites in `seen`). If there are more tips than `MAX_SEEN`, keep the author's own latest tip (if still a tip) plus the bytewise smallest remaining tips, then sort all chosen fingerprints strictly ascending bytewise.
- **`log_tips`:** Up to 8 × 8-byte prefixes of the author's childless events across all stored structurally valid events (accepted or rejected) in the membership DAG, smallest bytewise first if more than 8 exist, sorted strictly ascending bytewise—matching [groups-membership-spec.md](groups-membership-spec.md#7-how-events-travel-the-newcomer-and-catch-up).

### Hand-calculated size budget (arithmetic only — unverified)

Group text must be 1 to 512 bytes in UTF-8, a standard way to encode text. A message may carry up to 4 seen fingerprints, each 16 bytes. [OQ-6](#oq-6). Decided by the owner on 4 December 2026 (D-17).

| Item | Calculation (hand arithmetic; unmeasured in Rust) | Result |
|---|---|---|
| Signed header `M` (max) | `1 + 1 + 32 + 32 + 8 + 1 + (4×16) + 1 + (8×8) + 32` | **236 bytes** |
| Message `wire` (max 512-byte text) | `236 + 64 (sig) + 16 (salt) + 2 (len) + 512 (text)` | **830 bytes** |
| Retract `wire` / retracted `stub` (max) | `236 + 64 (sig)` | **300 bytes** |
| `Inner::GroupMsg` JSON (base64url) | `1,107` chars (`wire`) + ~`78` bytes JSON | **~1,185 bytes** (inside `MAX_INNER_BYTES = 4096`) |
| `Payload::Secure` first flight (82 B header) | `1,185` + `16` tag -> `1,201` B -> ~`1,602` B base64url -> outer `ProtectedContent` ~`1,990` B -> outer `crypto_box` | **~2,025 bytes** ciphertext (~`1,970` established; ~`1,360` plain) |
| Check vs. [protocol.md](protocol.md#size-bounds) stages | Direct frame (`8,103 / 8,208`), discovery hop (`5,895 / 6,624`), mailbox (`3,968 / 4,458`), `Redelivery` (`1,888` worst / `2,125` typical) | Fits direct, hop, mailbox, and typical `Redelivery` (only pathological all-3-digit JSON digits exceed `1,888`, recovered by receipt query or catch-up). Binary `wire` eliminates the 6× control-character expansion seen in JSON texts! |
| Catch-up `GroupMsgSync` batch | Up to `3` items, capped at **1,560 raw bytes** total (matches `GroupEvents` `3 × 520` B in [groups-membership-spec.md](groups-membership-spec.md#7-how-events-travel-the-newcomer-and-catch-up)) | ~`2.1 KiB` base64url; fits `MAX_INNER_BYTES`, discovery hops, and direct frames |

> **Important:** Real sealed measurements in `crates/pathweft-node/src/size_bounds.rs` are required before implementation to confirm whether any first-flight `Inner::GroupMsg` ever approaches the `Redelivery` worst-case digit bound ([Section 11](#11-required-tests-and-cross-checks-before-shipping-e-7)).

---

## 3. The group message record and per-member deliveries (D-11 K7)

### Why a separate group outbox is required

Pathweft's existing 1-to-1 outbox ([outbox.md](outbox.md)) holds **at most 64 entries** (`CAPACITY = 64`). If sending one message to a 25-member group created 24 ordinary outbox entries, just two group messages would take 48 of 64 places and crowd out personal texts, forward-secrecy `Hello`s, and `SessionReset`s.

Under [PROJECT_PLAN.md](../PROJECT_PLAN.md) decision D-11 K7 (1 Dec 2026), **every outgoing group message or retract gets one record in a separate group outbox (`outbox.json`), which spawns up to 24 per-member delivery rows inside that single record**. The 64-slot 1-to-1 outbox is untouched.

### Structure of one group outbox record

Each record stores the message data **once**, plus a delivery table for its target members:

- **Shared message fields (stored once per message/retract):**
  - `group_id`: 32-byte group ID.
  - `msg_id`: 32-byte `msg_id` (and `seq: u64`, `kind: message | retract`).
  - `channel`: owning app's `AppChannel`.
  - `wire_sealed`: the signed `wire` bytes sealed once at rest using the node's storage key ([Section 9](#9-storage-crash-safety-and-at-rest-encryption)).
  - `created_at_ms` and `expires_at_ms`: chosen by the app or owner within network bounds (`1 s` to `7 days`, default `24 hours`, per [relays-and-storage.md](relays-and-storage.md) Decision 3 and [app-interface.md](app-interface.md) Decision 8).
  - `hops`: chosen hop budget (`1..=8`, default `8`, per [relays-and-storage.md](relays-and-storage.md#starting-hop-limits-decided-18-november-2026)).
  - `skipped_pending_keys`: list of member `NodeId`s whose `key_state` was `pending` at send time (nothing is ever sealed or sent to an unaccepted changed key, per [groups.md](groups.md) Decision 3 and [groups-membership-spec.md](groups-membership-spec.md#8-group-introduced-keys-key-changes-what-apps-see)).
- **Per-member delivery rows (up to 24 rows, one per other accepted member in the resolved membership snapshot at send time):**
  - `recipient`: target member's `NodeId`.
  - `state`: `queued` | `in_flight` | `unconfirmed` | `delivered` | `expired` | `cancelled` | `cancelled_removed`.
  - `envelope_id` and `inner_id`: pairwise UUIDs used for routing, duplicate filtering, and matching delivery receipts (`inner_id` stays fixed across re-encryption under a `SessionReset`, matching [outbox.md](outbox.md#the-message-id-of-an-entry-version-8-optional)).
  - `first_flight`: optional `"hello"` | `"fallback"` when this copy started a forward-secrecy session.
  - `sealed_packet` and `mailbox_deposit`: cached pairwise envelope (and optional mailbox copy) **held only while this member row is `queued` (once sealed), `in_flight`, or `unconfirmed`**, then cleared as soon as the row reaches a terminal state (`delivered`, `expired`, `cancelled`, `cancelled_removed`) so completed records shrink to compact metadata.
  - `attempts`, `receipt_queries`, `redeliveries`, `next_attempt_at_ms`, `last_error`: same recovery counters and `1, 2, 4, 8, 16, 30 s` backoff schedule as [outbox.md](outbox.md).
  - `left` and `confirmed_ms` (D-56 step 2, 16 Dec 2026): for a copy of a message, not of a retraction, how the copy first left this device and when the member's receipt came. `left` is `{"at_ms":…,"over":"…","hops":[fewest,most]}`, written once the first write of the copy may have sent a byte, and never changed by a later write. `over` is `fixed` for a route set by hand and for a group-only member, whose route the person always sets by hand; for a path that was found it is the kind of its first link (`bluetooth`, `lan` or `other`) with the length the Network screen estimates; for a neighbour that proved on its own link to be the contact it is that link's kind with `hops` `[1, 1]`. `confirmed_ms` is set where the row becomes `delivered`. Both are optional and written only when known, so the file stays version 1 (D-50 point 2); on load the file is refused for either on a retraction's copy, for `confirmed_ms` on a copy that is not delivered, and for an impossible `left`. They are never sent and hold no text. Only the person's own chat reads them: each entry of `deliveries` in the built-in chat's `group_messages` carries them when known ([app interface](app-interface.md#built-in-android-chat-15-december-2026)); another app's `deliveries`, the app `group_outbox` and the owner's `group outbox` listing do not.

### Delivery lifecycle and edge cases

1. **Snapshot and own copy at send time.** When a message is queued, the node takes a snapshot of currently accepted members (excluding the author). Members on the personal block list **are included** in the fan-out ([groups.md](groups.md) Decision 12: withholding copies fails because blocked members can pull them from other members). Members with `key_state == pending` are excluded and listed in `skipped_pending_keys`. The author also stores their own copy in `messages.json` immediately so their app sees it and they can serve catch-up for it.
2. **Bounded per-member sealing window.** The worker must keep at most 8 sealed or transmitting member deliveries per group at once. Seal each `queued` row under that member’s per-contact session lock just before its first write (saving the session before marking `in_flight` and writing, matching [forward-secrecy-spec.md](forward-secrecy-spec.md#crash-safety-ordering-rules)). Online members are never starved behind offline `unconfirmed` members.
3. **Receipts, receipt queries, and redelivery.** Each member row acts like an independent pairwise delivery: after 10 seconds without an authenticated receipt, `in_flight` becomes `unconfirmed`, triggering one pairwise receipt query and then duplicate-safe `Redelivery` wrappers until `delivered` or `expires_at_ms` ([outbox.md](outbox.md)). When a group deposit label is known for that member's relay, the node also deposits a mailbox copy ([Section 8](#the-16-deposit-labels-vs-24-members-tension)).
4. **Member removed or key changed while still `queued`.** If the membership log resolves a removal for `recipient` (or marks their key `pending`) while their row is still `queued` (never transmitted), the worker transitions that row to `cancelled_removed` and never sends to them. Rows already `in_flight`, `unconfirmed`, or `delivered` are not taken back ([groups.md](groups.md) Decision 4; [groups-membership-spec.md](groups-membership-spec.md#12-decisions) O10).
5. **Pairwise `SessionReset` and re-encryption.** If one recipient sends a `SessionReset`, only that recipient's live delivery row is re-encrypted from the group record's single `wire_sealed` blob onto the new session with a fresh `envelope_id` and unchanged `inner_id` ([forward-secrecy-spec.md](forward-secrecy-spec.md#session-lifecycle); [outbox.md](outbox.md#reset-entries-and-re-encryption-version-9-optional)). The other 23 members are unaffected.
6. **Cancel and forget.** `group_outbox_cancel` cancels all remaining `queued` member rows on a record (`cancelled`). `group_outbox_forget` removes a group outbox record only after every member row has reached a terminal state (`delivered`, `unconfirmed`, `expired`, `cancelled`, or `cancelled_removed`).

---

## 4. Receiving, ordering, duplicates, and catch-up

### Pairwise group wire payloads

The payload names below correspond to [groups-membership-spec.md](groups-membership-spec.md#7-how-events-travel-the-newcomer-and-catch-up) and include the message-layer payloads. Every payload travels inside the pairwise encrypted envelope (as a `Payload` variant when plain, or inside `Inner` when `Secure`):

| Wire `kind` | Origin | Purpose | Uses outbox / receipts? |
|---|---|---|---|
| `group_events` | Membership spec | Carries 1–3 membership log events | Yes (pairwise outbox & receipts) |
| `group_have` | Membership spec | Membership DAG tips exchange | No (best-effort) |
| `group_msg` | This spec | Carries 1 newly sent signed message or retract (`wire`, plus `id` inside `Inner`) | Yes (group outbox & pairwise receipts) |
| `group_msg_have` | This spec | Announces message tips (`seen`) and per-author `seq` watermarks | No (best-effort) |
| `group_msg_want` | This spec | Targeted request for missing `msg_fp`s or `(author, seq)` ranges | No (best-effort) |
| `group_msg_sync` | This spec | Sends 1–3 requested items (`message` or `retracted_stub`, ≤1,560 B raw) + `unavailable` | No (best-effort) |
| `group_mailbox` | This spec | Privately shares or clears sender's group mailbox relay + deposit label | Yes (or best-effort retry on change) |

### Group version hint

E-7 must add the one-byte `version_hint` field to the encrypted membership summary `group_have` (`GroupHave`) when version 1 ships. The field says which membership log version the sender supports. Version 1 sends `1` and must accept higher hints without counting them as malformed. The hint lets a future design check version support before upgrading a group. It does not change the group's version. `group_have` also carries `after`, a 32-byte event id (hex in JSON; all zeros means "from the start") that is the page cursor for catch-up when the sender's log has more than 8 childless events; the membership spec §7 defines it, and a missing or malformed `after` is malformed. The [membership spec §7](groups-membership-spec.md#7-how-events-travel-the-newcomer-and-catch-up) defines the field. E-13 Q7. Decided by the owner on 4 December 2026 (D-17).

### Receiving a direct or mailbox group message (`group_msg`)

When a `group_msg` payload arrives from pairwise sender `S` (under `S`'s per-contact session lock if `Secure`):

1. **Authenticate sender & membership.** `S` must be verified by `crypto_box` (and `Secure` if used) and must currently be an **accepted member** of `group_id` in the local resolved membership state ([groups-membership-spec.md](groups-membership-spec.md#8-group-introduced-keys-key-changes-what-apps-see)). Otherwise drop with no receipt.
2. **Pairwise duplicate check.** Check whether `(ratchet_pub, n)` (for `Secure`) or envelope content hash (for plain) is already in the session's seen-label log or the group's bounded pairwise receipt cache. If so, resend the stored pairwise receipt unchanged without modifying any state ([forward-secrecy-spec.md](forward-secrecy-spec.md#duplicates-redelivery-and-receipts)).
3. **Strict decode.** Parse `wire` per [Section 2](#strict-decoding-rules). Drop malformed data (no receipt) and count toward the per-sender malformed rate limit.
4. **Check `log_tips` availability.** Every 8-byte prefix in `M.log_tips` must match a stored structurally valid membership event in `membership.json`. If any prefix is unknown, place `(S, wire, pairwise_metadata)` into a bounded **unverified group message buffer** (32 messages / 64 KiB per group, 7-day expiry, oldest evicted when full), trigger a rate-limited `group_have` to `S` ([groups-membership-spec.md](groups-membership-spec.md#7-how-events-travel-the-newcomer-and-catch-up)), and **withhold the pairwise receipt until verification completes**.
5. **Check author authority in `S(M.log_tips)`.** Resolve the membership state `S(M.log_tips)` from the ancestors of `M.log_tips` in the local membership DAG (using [groups-membership-spec.md](groups-membership-spec.md#4-resolution-strong-removal-and-concurrent-admins)).
   - For `kind = 0x01` (`message`): `M.author` must be an **accepted member** in `S(M.log_tips)`.
   - For `kind = 0x02` (`retract`): apply the authority rules in [Section 5](#5-signed-retract-groupsmd-decision-11).
   - *Why `S(M.log_tips)` instead of the current member list?* Because an offline member catching up later must still verify and accept genuine messages written before the author later left or was removed.
6. **Group-level duplicate & tombstone check (`msg_id`).** Look up `msg_id` in `messages.json`:
   - If `msg_id` is already held (for example, it arrived earlier via catch-up from another member, is already a retracted tombstone, or is already a hidden stub from a blocked member): **do not** store or notify the app a second time, **do** save the pairwise receipt slot and advanced session, and send the pairwise receipt so `S`'s group outbox stops retrying.
   - If `msg_id` is new: apply [blocking](#6-personal-blocking-inside-groups--hidden-not-dropped) before storing content. Commit `messages.json` durably first, then save the advanced session (and delete any consumed hello key), then emit `group_msg_received` only for visible messages, and finally mint, save, and send the pairwise receipt ([Section 9](#9-storage-crash-safety-and-at-rest-encryption)).

### Ordering, duplicates, and equivocation (`groups.md` Decision 5)

- **Content-addressed identity:** Every message is keyed by its 32-byte `msg_id`. Copies arriving directly, via `Redelivery`, via mailbox pickup, or via catch-up from multiple peers collapse into one record.
- **Causal order without clocks:** Each message's `seen` list names the 16-byte `msg_fp` fingerprints of the latest messages the author had already received. A reply therefore always sorts after what it answers without relying on device clocks. Pathweft exposes `seq`, `seen`, resolved parent `msg_id`s, and `received_at_ms` to the app; display ordering of concurrent unrelated messages is the app's choice ([groups.md](groups.md) Decision 5). Since E-72 the pages of `group_messages` already come in such an order ([below](#what-the-chat-shows-e-72)).
- **Equivocation (`author_fork`):** If a member signs two different messages with the same `(author, seq)`, both valid signatures verify and both are keyed by their distinct `msg_id`s. To bound storage against a spammer, Pathweft stores **at most 2 distinct valid messages per `(author, seq)`** (ignoring further forks for that `(author, seq)`), and emits `conflict { group_id, kind: "author_fork", author, seq, msg_ids }` so all honest members see the same warning (mirroring `author_fork` in [groups-membership-spec.md](groups-membership-spec.md#2-hash-dag-or-per-author-chain-recommendation-dag)).

#### What the chat shows (E-72)

**Built 17 December 2026 (owner decision D-66; `crates/pathweft-node/src/groups/chat_order.rs`); the review's fixes the same day ([review](../work/review-e72-2026-12-17.md)). Node and JVM tests pass; not run on real phones.** Until then the chat pages of `group_messages` were in local arrival order, so a message fetched by catch-up after being away appeared at the bottom, below newer ones. Now Pathweft orders the pages itself, from what every item already carries, with no protocol change and no clock:

- **Seen.** An item that names another item's fingerprint in `seen` stands below it. This is a fact: the fingerprint is part of a hash of the named item, so that item existed first.
- **Number.** One author's items stand in the order of their `seq`. This is the author's word, so it is kept to the author's own items:
  - A number is a hard rule when placing: an item waits for the author's lower numbers, and a lower number still waits for everything it had seen.
  - When an item counts as arriving (below) is worked out from what was seen alone. A number then passes it on only to the author's own lower numbers (an author's message fetched late with a lower number takes the place of their next higher one), never to the items those had seen.
  - A number that contradicts what was seen (a member who signed a lower number after seeing a later item through others) is left out, and what was seen stays: every number inside a loop of the two relations together is left out at once, so the result does not depend on which number is looked at first. One pass over the items and their links finds the loops, so a read stays linear in the store (about 512 items) also when a member signed such a number.
  - **Why a member M's numbers can move only their own messages.** Call an item *out of M's reach* when it is not M's and no item of M stands above it by `seen` or by its author's numbers (it had not seen one of M's items, directly or through others, and neither had a lower number of its author). Everything above such an item is out of M's reach too, since an item above it in M's reach would put it in M's reach; so when it may go next never depends on M's numbers. When it counts as arriving comes from what was seen and from its own author's numbers, never from M's. Whether one of its author's numbers is left out depends only on loops among items out of M's reach, since a loop through one of M's items puts every item on it in M's reach. Placing always takes the smallest item that may go next, so the items out of M's reach come in the same order whatever numbers M signs. M's numbers can move only M's own items and items that stand below one of them anyway: replies to M's messages, and their authors' later messages. Tests: the review's attack (an item with a high number that nobody else had seen, then a lower number that names the end of another member's branch) moves nobody else; in 600 random histories where one member signs any numbers, the order of everything out of that member's reach is the same as with other numbers and with honest ones.
  - Known limits. A member who signs a new message with a number below their earlier ones and names nothing in `seen` makes it stand above those earlier messages, as an honest message fetched late would. The other way round, a member can make an earlier message of theirs stand lower by signing a later one with a lower number that names newer messages; replies to that earlier message stay below it. An honest app does neither; a number this phone already holds from them is a fork and is reported as `author_fork`, and the time below a message is still when it arrived here. With honest numbers, when an author's message is linked to their later one only by its number (the messages between are not held), a late message it had seen does not move up with it: it stands where it counts as arriving, and that author's later messages wait below it. The argument above is about numbers. A member's `seen` links can still choose when other members' rows move: an item counts as arriving when the first item that had seen it arrived, so a member who holds back one of their own items that names the end of another member's branch, and later releases it, lifts that branch above rows that arrived before it, and nothing is counted if the released item is a retract (E-72 re-check L-b; the final order is still one the messages allow, and an honest late message does the same, L3).
- **Through everything held.** Both relations are followed through every item the store holds, also those the chat does not show: retracts, retracts still waiting for their target, hidden stubs and messages of blocked authors. A retracted message keeps its place as a placeholder. Two items of one `(author, seq)` (a fork) are not ordered by the number; they stand between the author's lower and higher numbers. An item the store does not hold (not yet fetched, pruned) links nothing.
- **The rest, as they arrived.** Of the items that may go next, the one that arrived first goes first, where an item counts as arriving when the first item that had seen it (directly or through others) arrived. So when everything arrives in the order it was written the chat is in arrival order, as before; a message fetched later stands just above the first message that had seen it, and a row that was shown already can move up with it when the late message had seen that row (directly or through others); a new item that nothing held had seen goes to the bottom and nothing moves. Two members who wrote without knowing of each other can see their messages in different orders on different phones (decision 5 leaves that to the app).
- **Pages.** The order is computed over the whole store on every read, and a page is a slice of it, so for one state of the store no row is on two pages or on none. The page sizes and the offsets from the newest row are unchanged. `received_at_ms` stays the time this device received the row. The owner's listing (`pathweft group messages`) stays in arrival order: it lists the store, not the chat.
- **What the person is told.** A message that arrives above rows that were there already can land out of sight. The person's own chat passes the ID of the row that had arrived last (`since`) and learns which texts of others arrived above older rows since (`earlier` and `earlier_ids`, [app interface](app-interface.md#built-in-android-chat-15-december-2026)). Only texts that arrived since are counted, not rows that were there already and moved up. The Android chat then says "2 earlier messages arrived above" below the newest message until they were on screen ([android](android.md#one-chat-d-56-step-2-16-december-2026)). Read marks and unread counts go by message ID and are not changed by the order.

### Catch-up from other members (`groups.md` Decision 5)

Unlike [announcement feeds](feeds-spec.md#catch-up-from-relays-only-decided-by-the-owner-19-november-2026)—where personal phones refuse catch-up and pull only from listed relays so nobody learns what feeds they follow—**private groups catch up exclusively between authenticated group members over their encrypted pairwise channels**, never through relays.

#### When catch-up triggers

1. **Missing `seen` parent:** A received message cites a `msg_fp` in `seen` that is not in `messages.json` (neither a stored message, a retract tombstone, nor a hidden-message stub).
2. **Sequence gap:** A message from `author` arrives with `seq > highest_contiguous_seq(author) + 1` (and the skipped numbers are not known tombstones/stubs).
3. **Proactive sync (`group_msg_have`):** Sent when a pairwise session with a group member becomes active, on startup after downtime, or when a peer's `log_tips` advance—rate-limited under the catch-up limits below. This ensures a phone that was offline longer than 7 days catches up even if no new messages arrive right after it reconnects.

#### Three-step targeted pull (avoiding duplicate storms)

```text
Alice (missing items)                                    Bob (reachable member)
   |                                                          |
   |--- group_msg_have (tips, watermarks) ------------------->|  1. Compact check
   |<-- group_msg_have (tips, watermarks) --------------------|  (only if Bob is ahead)
   |                                                          |
   |--- group_msg_want (ids <= 8, ranges <= 4) -------------->|  2. Pull from ONE peer at a time
   |<-- group_msg_sync (items <= 3, <= 1560 B, unavailable) --|  3. Up to 3 messages or stubs
```

1. **`group_msg_have`:** Carries up to 8 current message tips (`msg_fp`) and up to 25 per-author highest contiguous sequence numbers (`{ author, seq }`). A receiver whose local store has messages/watermarks the sender lacks answers with its own `group_msg_have` (never blind-pushing messages, so 24 peers do not flood the requester at once).
2. **`group_msg_want`:** The requester chooses **one reachable member at a time** who appears ahead (rotating to another member on timeout or `unavailable`) and sends `ids` (up to 8 missing `msg_fp`s) and/or `ranges` (up to 4 `{ author, from_seq, count }` spans).
3. **`group_msg_sync`:** The responder checks each requested item, enforces pre-join history rules (below), and replies with up to 3 items (total raw item bytes ≤ **1,560 bytes**) plus an `unavailable` list of any requested `msg_fp`s it cannot or will not serve. Each `SyncItem` is either:
   - `message { wire }`: full message bytes (never used if retracted!).
   - `retracted_stub { stub, retract_wire }`: the text-free `M || signature` prefix plus the signed `retract`.

#### Catch-up limits

Answer with at most one `group_msg_sync` per peer per group per 10 seconds. Each reply must fit both limits of 3 items and 1,560 raw item bytes. A reply cannot fit two maximum-size 830-byte messages. Request each missing set from one reachable peer at a time.

Accept at most 128 `group_msg` and `group_msg_sync` frames combined per sender per group per hour. Buffer at most 32 messages and 64 KiB per group while waiting for missing membership events. Store at most 2 distinct messages per author and sequence number. After 20 malformed group-message frames in an hour, ignore the sender's group-message frames in that group for 1 hour. The pause is a fixed one hour from the 20th malformed frame and is not extended by malformed frames arriving during it. Membership-log traffic uses the limits in the membership spec. [OQ-8](#oq-8). Decided by the owner on 4 December 2026 (D-17).

In a version 2 group, a snapshot can eventually remove the membership events needed to check an older message. If the required history is missing, report `group_msg_gap` or reply `unavailable`. The current member list cannot prove that the requester belonged to the group when that message was sent. See [E-13 epoch retention](groups-membership-spec.md#retaining-the-previous-epoch-pruning-and-grouphave-across-epochs).

#### Enforcing Decision 4: no pre-join history for newcomers

Under [groups.md](groups.md) Decision 4, a newcomer must **not** automatically receive messages sent before they were added:

- Before placing any stored item `X` into `group_msg_sync` for requester `R`, the responder **must verify two facts**:
  1. `R` is currently an **accepted member** of `group_id`, AND
  2. `R` was an **accepted member in `S(X.log_tips)`** (the resolved membership view at the `log_tips` carried by `X`).
- If `R` was not a member in `S(X.log_tips)`, the responder **refuses to send `X`** and lists `X`'s fingerprint in `unavailable` (using the exact same `unavailable` signal as for pruned or unknown messages, so the responder does not leak details about pre-join messages).
- On the requester side, if a post-join message cites a `seen` fingerprint that lies before the requester's own `add` event (or that all reachable members return as `unavailable`), Pathweft records it as an expected pre-join boundary rather than retrying forever.
- **Explicit app re-sharing:** If an app lets a member voluntarily share earlier history with a newcomer ([groups.md](groups.md) Decision 4), the app sends those texts as new sealed copies (or a separate app-level payload), never via automatic Pathweft catch-up.

#### Unrecoverable gaps (`groups.md` Decision 5)

If a post-join missing message is reported `unavailable` by reachable members or remains unresolved past the catch-up retry budget (e.g., all copies were evicted or the only holders left/wiped their phones), Pathweft emits `group_msg_gap { group_id, missing_fps, missing_seqs }` to the app rather than silently ignoring the hole.

---

## 5. Signed retract (`groups.md` Decision 11)

There is **no "delete for everyone"** in Pathweft: copies already received stay on those phones, and apps must say so clearly to users ([groups.md](groups.md) Decision 11). There is no mute or moderator role in version 1.

A signed retract (`kind = 0x02`) names `target_msg_id` (32 bytes) and carries its own `author`, `seq`, `seen`, `log_tips`, and Ed25519 `signature`.

### Authority rules

A retract `R` targeting message `T` is valid only when **all** hold:
1. `R.author` was an **accepted member** in `S(R.log_tips)`, AND
2. Either:
   - **Author self-retract:** `R.author == T.author`, OR
   - **Admin retract:** `R.author` was an **accepted admin** in `S(R.log_tips)`.

### How phones handle a valid retract

- **Phones that already hold `T`:**
  1. Mark `T` locally as retracted (`retracted_by = R.author`, `retract_msg_id = R.msg_id`, `by_admin`), and emit `group_msg_retracted { group_id, target_msg_id, by, by_admin }` so the app can update its display (for example, showing *"removed by an admin"*).
  2. **Stop handing out `T`'s `text` and `salt` in catch-up immediately.** When a peer later requests `T` via `group_msg_want`, serve only `retracted_stub { stub: T.M || T.signature, retract_wire: R.wire }` (zero bytes of retracted text; dictionary-resistant because `salt` is withheld).
  3. A phone may keep its already-delivered copy until the person or app forgets it, or until its retention limit is reached. Erase the text and salt then. Any remaining tombstone follows the group storage limits in §8.
- **Phones catching up (never held `T`):**
  1. Receive `retracted_stub { stub, retract_wire }` in `group_msg_sync`.
  2. Verify `stub`'s Ed25519 signature (`M || signature`), check `stub.msg_id == R.target_msg_id`, verify `R`'s signature and authority (`R.author == stub.author` or admin in `S(R.log_tips)`).
  3. Store the tombstone (`target_msg_id`, `msg_fp`, `stub.seen`, `retracted_by`) without storing or showing any text, and **never treat `T` as missing or ask other peers for `T`'s text**.

### Out-of-order retract (when `R` arrives before `T`)

- **If `R.author` is an admin in `S(R.log_tips)`:** Authority is proven immediately without needing `T`. Store an active retract tombstone right away. If `T` arrives later (for example via an in-flight mailbox copy), never display `T`'s text to any app and never serve `T` in catch-up (still send the pairwise transport receipt if `T` arrived directly so the sender clears their outbox).
- **If `R.author` is NOT an admin in `S(R.log_tips)`:** Pathweft cannot yet confirm whether `R.author == T.author`. Store `R` in a bounded `pending_retracts` list (proposed max 64 per group) and **keep pulling `T` / `T`'s stub normally**. This prevents a malicious non-admin from silencing someone else's message by racing a forged retract ahead of it. When `T` or `T`'s stub arrives:
  - If `T.author == R.author`, immediately apply the retract (never show `T`'s text).
  - If `T.author != R.author`, discard the unauthorized retract and deliver `T` normally.

---

## 6. Personal blocking inside groups — hidden, not dropped

Under [groups.md](groups.md) Decision 12 (PENDING D-6 B1–B3), personal blocking lives in **one shared block list inside Pathweft**, checked before any app sees anything ([PENDING.md](../PENDING.md) E-14).

### How group blocking differs from 1-to-1 blocking

| Aspect | 1-to-1 message from a blocked contact | Group message from a blocked member |
|---|---|---|
| **Message delivery to apps** | Dropped before any app sees it. | **Hidden, not dropped:** never sent to any app, omitted from `group_messages`, never triggers `group_msg_received`, and **never wakes the app** ([app-interface.md](app-interface.md) Decision 8). |
| **Local record on blocker's phone** | Nothing kept. | Keeps the signed header stub and its message identifiers to satisfy `seen` references. |
| **Membership & admin events** | Not applicable. | **Still processed normally:** blocking does not alter group membership, and membership events or admin retracts signed by a blocked member still resolve so membership states do not split. |
| **Blocker's own outgoing sends** | Not sent to blocked contact. | **Still sent to the blocked member** (`groups.md` Decision 12): withholding copies fails because they pull them from other members via catch-up. To stop them reading future messages, leave the group or ask an admin to remove them. |
| **Mailbox label** | Personal deposit label removed (`D-6 B2`). | Blocking a user leaves the shared group label in place. |
| **Pairwise receipt for direct copy** | None sent (`D-6 B2`). | Send the pairwise transport receipt after a valid group payload is verified and saved. |

For a blocked member's new message, keep only the signed header stub (`M || signature`), `msg_id`, and `msg_fp` as a hidden record. Discard the salt and text before writing to disk. Unblocking lets future messages through. Existing hidden records stay hidden. [OQ-3](#oq-3). Decided by the owner on 4 December 2026 (D-17).

Return the normal pairwise receipt for a valid group payload from a blocked member. A transport receipt confirms delivery, and the message stays hidden from apps and wake signals. One-to-one messages from blocked contacts still get no receipt. [OQ-9](#oq-9). Decided by the owner on 4 December 2026 (D-17).

---

## 7. How apps see group messages (grants, `groups` permission, Pathweft confirmations)

This section combines [groups.md](groups.md) Decision 13, [app-interface.md](app-interface.md) Decisions 7–8, and [groups-membership-spec.md](groups-membership-spec.md) §§8–9.

### Group ownership and Pathweft visibility

- **Owned by its creating app:** Every group belongs to one `AppChannel` (on Android, the app's verified package name; on desktop, the approved app's `channel`). Only that app can list the group, read its messages, or send to it.
  - The [membership spec §1](groups-membership-spec.md#1-events-and-exact-encoding) requires the creating app’s `channel` in the signed `create` event. Pathweft must use that value to route the group to its owning app. [OQ-2](#oq-2). Decided by the owner on 4 December 2026 (D-17).
- **Pathweft sees every group:** The Pathweft owner app (Android UI and desktop control socket) lists **every** group across all apps and lets the owner inspect members or leave any group at any time.

### Separate `groups` permission and raised contact limit

1. **Additive grant field:** App grants gain `groups: bool` (default `false`). An app asks for `groups: true` in `request_access`, and `access_status` reports both `groups` and whether the node supports the group feature (matching [app-interface.md](app-interface.md) Decision 8's additive SDK compatibility rule).
2. **Enforced on every group call:** Without `groups: true`, every group operation returns an access-denied error.
3. **Contact limit per grant.** The owner may select 32 distinct pinned contacts on desktop or Android. Existing grants keep their contacts. [OQ-4](#oq-4). Decided by the owner on 4 December 2026 (D-17).
4. **Adding vs. seeing non-contacts:**
   - An app can call `group_add` **only** for `NodeId`s listed in that app's approved contact grant.
   - Group members introduced by another admin who are not the user's personal contacts **do not count** against the grant's contact limit, and are visible to the app **only inside `group_members` for that group** ([groups.md](groups.md) Decision 13). They can never be passed to 1-to-1 `send` or `queue`.

### Pathweft-only confirmations (never by the group's app alone)

Under [groups.md](groups.md) Decision 13 and [app-interface.md](app-interface.md) Decision 7 (D-6 A2):
- **Group invitations** (`pending_invites`) and **changed member keys** (`key_changed_pending`) are confirmed or declined **only inside the Pathweft app** (Android owner screen / desktop owner control socket).
- The group's app receives notifications (`invited`, `key_changed_pending`) so it can show its own UI telling the user to open Pathweft, **but the app interface exposes no accept/decline/approve command for either one**.

### App operations vs. Pathweft owner operations

| Operation | Callable by approved app (`groups: true`, scoped to own `channel`)? | Callable by Pathweft owner? | Notes / returned data |
|---|---|---|---|
| `group_list` | Yes (own `channel` only) | Yes (all groups) | Returns `group_id`, `name`, `channel`, member count, **`fanout_copies` cost hint** (`accepted_other_members`, Decision 1), pending key changes, and gaps. |
| `group_members` | Yes (own `channel` only) | Yes | Per member: `node_id`, `role`, `label`, `introduced_by`, `verified`, `key_state`, and pairwise forward-secrecy state (`secure` / `first_flight` / `plain` / `strict_blocked`). |
| `group_create` | Yes | Yes | Creates group bound to `channel`. |
| `group_add` | Yes (granted contacts only) | Yes (any pinned contact) | App calls fail if target is not in the app's contact grant. |
| `group_remove`, `group_promote`, `group_demote`, `group_leave` | Yes (own `channel`) | Yes (any group) | Follows [groups-membership-spec.md](groups-membership-spec.md). |
| `group_send` | Yes (own `channel`) | Yes | Optional `lifetime_ms` (1 s–7 days, default 24 h) and `hops` (1–8, default 8). Returns `msg_id`, `seq`, `fanout_copies`, `skipped_pending_keys`, and `first_flight_members`. |
| `group_retract` | Yes (own `channel`) | Yes | Sends signed retract for `target_msg_id` (requires author or admin authority). |
| `group_outbox`, `group_outbox_cancel`, `group_outbox_forget` | Yes (own `channel`) | Yes | Shows per-member delivery states without leaking private text; cancel stops only `queued` copies. |
| `group_messages`, `group_message_read`, `group_message_forget` | Yes (own `channel`) | Yes | Omits hidden messages from blocked senders; marks retracted messages (`retracted_by`, `by_admin`); shows causal parents (`seen` resolved to `msg_id`s), `seq`, and any `group_msg_gap`. |
| `group_invite_accept`, `group_invite_decline` | **No (refused)** | **Yes (Pathweft only)** | Enforces D-6 A2 (`groups.md` Decision 13). |
| `group_accept_key_change` | **No (refused)** | **Yes (Pathweft only)** | Enforces D-6 A2 (`groups.md` Decision 13). |

For an approved app, both `group_send` and `group_retract` must queue a record in the group outbox. Return `msg_id`, `seq`, `fanout_copies`, `skipped_pending_keys`, and `first_flight_members` as soon as the record is saved to disk. Apps can check delivery later through `group_outbox` or delivery events. [OQ-10](#oq-10). Decided by the owner on 4 December 2026 (D-17).

### Revocation, uninstall, and wake

- **Revoking access or `groups` permission:** Immediately blocks further group calls from that app without leaving any groups or deleting the membership log; re-approving restores access.
- **Uninstalling the owning app on Android.** When Android reports the uninstall, Pathweft must delete cached text and salt and keep text-free stubs and the membership log. The person stays in the group and can leave through Pathweft. [OQ-7](#oq-7). Decided by the owner on 4 December 2026 (D-17).
- **Background wake:** Follows [app-interface.md](app-interface.md) Decision 8 (E-8)—a content-free wake signal, at most once per app per minute, **never** triggered by a blocked member's hidden message, and no wake on desktop in version 1.

---

## 8. Limits

### Existing limits

| Resource | Decided limit | Source |
|---|---|---|
| Group size | `MAX_MEMBERS = 25` (1 sender + up to 24 other members) | [groups.md](groups.md) Decision 1; [groups-membership-spec.md](groups-membership-spec.md#1-events-and-exact-encoding) |
| Membership log | `MAX_EVENTS = 1024`, `255` per author, `32` reserved for remove/demote/leave, `4096` stored valid events, `MAX_PARENTS = 8`, `MAX_EVENT_WIRE = 520` B | [groups-membership-spec.md](groups-membership-spec.md#1-events-and-exact-encoding) & §12 (O7, O13) |
| Envelope & frame bounds | `MAX_INNER_BYTES = 4096`, `MAX_PLAINTEXT_BYTES = 8192`, `MAX_CIPHERTEXT_BYTES = 8208`, frame `32 KiB`, discovery hop `24,000` B | [protocol.md](protocol.md#size-bounds); [forward-secrecy-spec.md](forward-secrecy-spec.md#sizes-checked-against-the-existing-bounds) |
| Lifetime & hop reach | Lifetime `1 s..7 days` (default `24 h`); hops `1..8` (default `8`) | [relays-and-storage.md](relays-and-storage.md) Decision 3; [app-interface.md](app-interface.md) Decision 8 |
| 1-to-1 outbox | `64` entries, `1 MiB` file, `10 s` receipt wait, `1, 2, 4, 8, 16, 30 s` retry backoff | [outbox.md](outbox.md#resource-limits) |
| 1-to-1 inbox | `64` entries, `2 MiB` file; per-app share `16` / `512 KiB`, all-apps `48` / `768 KiB`, `16` own reserved, `7-day` expiry + `24 h` start grace | [inbox.md](inbox.md#storage-and-limits); [app-interface.md](app-interface.md#app-shares-and-expiry-e-15) (E-15) |
| Relay mailbox | `16` labels/mailbox (`MAX_INVITE_LABELS = 16`, `PickupConfig` 1–16); `8` waiting/label, `32` waiting/mailbox, `128` waiting/relay, `128` labels/relay; markers `32`/label, `1024`/relay (do not count against deposits); `16 KiB` sealed copy; `4 MiB` file | [relay-mailbox-spec.md](relay-mailbox-spec.md#lifetime-retries-and-bounds); [mailbox-invites-spec.md](mailbox-invites-spec.md#relay-store-bounds); D-9 / E-20 |
| App registry | `16` apps, `32` contacts per grant, `64 KiB` desktop file; the owner CLI joins paged replies | [apps.rs](../crates/pathweft-node/src/apps.rs); [groups.md](groups.md) Decision 13 (E-7) |
| Double Ratchet | `MAX_SKIP = 1000`, `MAX_STORED_SKIPPED = 2000`, `8-day` skipped-key expiry (set clock), `800` receipt fallback, `950` send cap, `8` live `Hello`s | [forward-secrecy-spec.md](forward-secrecy-spec.md); [sessions.md](sessions.md) (E-23) |

<a id="the-16-deposit-labels-vs-24-members-tension"></a>
### Group mailbox deposit labels

Each recipient must use one shared deposit label per group for offline copies. Share it privately with current members using encrypted `group_mailbox` messages. Replace the label only when a member is removed. Each group label can hold at most 8 waiting copies within the mailbox's limit of 32. When a relay refuses more copies, members can recover messages through catch-up if a peer still holds them. Group and personal labels share the same limits of 16 per mailbox and 128 per relay. A group without an available label uses online delivery and member catch-up. [OQ-1](#oq-1). Decided by the owner on 4 December 2026 (D-17).

**Honest current routing limit.** Under [relay-mailbox-spec.md](relay-mailbox-spec.md#use-discovered-paths), depositing to a mailbox over a *discovered* route today requires the relay to pin each sender's route key (`mailbox_route_contacts`). Group-introduced non-contacts do not have that manual relay provisioning. Until public-relay discovery ([PENDING.md](../PENDING.md) E-18) removes that manual step, offline mailbox deposits from non-contact group members work only when the sender can reach the relay directly (address shared in `group_mailbox`) or already has a configured route; otherwise delivery relies on direct/discovered online paths and member-to-member catch-up.

### Group storage limits

Keep group message storage and the group outbox separate from the one-to-one inbox and outbox. Limit each device to 16 active and pending groups combined. The existing limit of 8 pending invites still applies.

Each group's `messages.json` must hold at most 256 retained messages plus 256 tombstones or stubs, within 1 MiB. Retain these records for up to 30 days after arrival, subject to the clock rules in §9 and earlier eviction when count or byte limits would be exceeded. Each group's `outbox.json` must hold at most 16 records and 1 MiB, with at most 64 records across all groups. Each group can have at most 8 member deliveries sealed or transmitting at once. Clear a member's sealed packet when its delivery finishes. [OQ-5](#oq-5). Decided by the owner on 4 December 2026 (D-17).

---

## 9. Storage, crash safety, and at-rest encryption

### File layout and permissions

Group state lives beside the node's control socket under a private folder `<control>.groups/<group_id>/` (folder mode `0700`, files mode `0600`), excluded from macOS Time Machine (standing rule R-2) and Android cloud/device-to-device backups (A-1). The existing 1-to-1 `outbox.json` and `inbox.json` formats do not change:

- `membership.json` — owned by [groups-membership-spec.md](groups-membership-spec.md).
- `messages.json` (`version: 1`) — owns `next_seq`, retained group messages (plaintext + salt encrypted at rest), retracted stubs/tombstones, `pending_retracts`, blocked-member hidden stubs, per-author contiguous watermarks, and a bounded per-group pairwise receipt cache (for `Secure` duplicates).
- `outbox.json` (`version: 1`) — owns outgoing group message records and per-member delivery rows ([Section 3](#3-the-group-message-record-and-per-member-deliveries-d-11-k7)).

Every mutation follows the exact atomic write protocol of [outbox.md](outbox.md#persistence-and-ownership): serialise secret/text-bearing payloads using `pathweft_core::to_zeroizing_json` (so no reallocated buffer leaves secrets in freed memory), write to a mode-0600 temporary file, `fsync` the file, atomically rename, and `fsync` the parent directory. Files are bound to the owner's `NodeId` and reject symlinks, foreign owners, loose permissions, oversized files, and unknown versions without clearing them.

### At-rest encryption

Message text and `salt` (in `messages.json`) and `wire_sealed` (in `outbox.json`) are encrypted at rest using the node's existing storage key derived from the identity seed (`HKDF-SHA256`, info `"pathweft/at-rest/v1"`, XChaCha20-Poly1305 with a fresh random 24-byte nonce per blob, stored as `0x01 || nonce || ciphertext || tag`), matching [inbox.md](inbox.md#entries-that-carry-their-payload-version-2-optional) and [outbox.md](outbox.md#entries-that-carry-their-payload-version-5-optional).

The AEAD associated data binds `(store_kind, group_id, msg_id)`—for example `"group_messages"` or `"group_outbox"`—so encrypted blobs cannot be swapped across stores, groups, or messages.

**Honest limit (same as 1-to-1 inbox/outbox):** The storage key is derived from the identity seed stored on the same device. At-rest encryption protects copied store files; it does not protect saved messages against someone who steals an unlocked phone or the identity seed.

### Crash-safety ordering

- **Author signing & queuing:**
  1. Persist `next_seq + 1` durably in `messages.json` **before** signing (crash loses one sequence number, never reuses one).
  2. Sign `wire`, encrypt text/salt at rest, and durably save the author's own copy in `messages.json` and the single group record in `outbox.json`.
  3. For each delivery row (under that member's per-contact session lock): advance and durably save the pairwise session **first**, then save `sealed_packet` and `in_flight` in `outbox.json`, then write to the network (exact crash order from [forward-secrecy-spec.md](forward-secrecy-spec.md#crash-safety-ordering-rules): crash loses at most one ratchet message number, never reuses a key).
- **Recipient receiving (`group_msg`):** Under the sender's per-contact session lock:
  1. Decrypt on a **copy** of the pairwise session.
  2. Strictly decode and verify `wire` against `S(M.log_tips)`.
  3. Apply the block list before writing content. Durably save the message or its tombstone or stub, and the pairwise receipt slot, in `messages.json`.
  4. Durably save the advanced pairwise session (and delete any consumed hello key).
  5. Notify the app (only if not hidden/retracted).
  6. Mint, save (session + `messages.json` receipt slot), and send the pairwise receipt.

### Expiry and clock rules

Time-based pruning of retained messages and tombstones mirrors [E-15](app-interface.md#app-shares-and-expiry-e-15) and [D-13](../PENDING.md): the device clock is used only when set on or after `1 January 2025`, and nothing expires by wall time during the first **24 hours of monotonic running time after each node start**, giving apps and offline catch-up time after long power-offs. Count/byte bounds (evicting the oldest messages first) remain active at all times so files never overflow on clockless devices.

---

## 10. What the relay sees

Pathweft stays honest about what relays can and cannot observe ([groups.md](groups.md) Decision 1; [relay-mailbox-spec.md](relay-mailbox-spec.md#credential-and-copy-binding)):

| Relay role | Hidden from the relay | Visible to the relay (honest metadata limits) |
|---|---|---|
| **Transit relay** (forwards packets in real time) | Message text, `group_id`, group name, owning `channel`, member list, `seq`, `seen`, `log_tips`, retracts, and whether traffic is 1-to-1 or group. With `protected_links: true`, radio/LAN bystanders see only scrambled frames. | Packet size and timing. On manually routed envelopes: source and destination `NodeId`s and mutable hop budget. On discovered routes: path labels instead of permanent `NodeId`s. **Group fan-out correlation:** sending one message produces up to 24 envelopes of nearly identical size at nearly the same time from one source, which an observer can infer is a group send (no length padding or cover traffic in v1). |
| **Mailbox relay** (holds offline copies) | Message text, `group_id`, `channel`, member list, and permanent personal `NodeId`s (mailbox uses a separate `pickup_key`). | Deposit label, `pickup_key`, sealed copy size, deposit/pickup timestamps, and which labels are collected together by one `pickup_key`. With one label per group and recipient, the relay can correlate deposits under the same label. The label itself does not identify the sending member. |
| **Relay catch-up** | *(No relay ever holds or serves group history.)* | None — group catch-up is strictly member-to-member. |

---

<a id="12-required-tests-and-cross-checks-before-shipping-e-7"></a>
## 11. Required tests and cross-checks (before shipping E-7)

No code exists yet. Before group messages are considered ready:

1. **Known-answer encoding & strict decoding:** Fixed-seed vectors for `kind = 0x01` (`message`), `kind = 0x01` retracted `stub`, and `kind = 0x02` (`retract`) verifying `M`, `text_commit`, `msg_id`, `msg_fp`, and `signature` byte-for-byte; RFC 8032 Ed25519 vector; strict rejection of every malformed rule in [Section 2](#strict-decoding-rules).
2. **Real-object `size_bounds.rs` measurements:** Measure real sealed envelopes for 512-byte ASCII, multibyte UTF-8, and 512-control-character group messages across plain, `Secure` first flight, `Secure` established, `Redelivery`, sealed mailbox copy, discovery hop, and 1,560-byte `group_msg_sync` batches.
3. **Group outbox isolation (D-11 K7):** Queuing a 24-member group message leaves all 64 slots of the 1-to-1 outbox empty; partial offline delivery retries only unconfirmed peers; removing a member transitions `queued` rows to `cancelled_removed`; `key_state == pending` members are skipped; a `SessionReset` from one member re-encrypts only that member's row without touching the other 23; crash simulation at every step in [Section 9](#crash-safety-ordering).
4. **Ordering, equivocation & catch-up:** Out-of-order arrival sorted by `seen` + `seq`; >7-day offline catch-up in a quiet group; **Decision 4 pre-join check** (a newcomer cannot pull messages whose `S(M.log_tips)` excluded them, and receives `unavailable`); missing `log_tips` buffering + `group_have` recovery; `group_msg_gap` reported when no reachable peer holds a post-join message; equivocation capped at 2 distinct messages per `(author, seq)` with `author_fork` reported.
5. **Signed retract:** Author self-retract; admin retract of another member's message; out-of-order admin retract blocks later arrival of `T`; out-of-order unauthorized non-admin retract cannot censor another member's message; retracted `text` and `salt` are never sent in `group_msg_sync`; catching-up peer accepts `retracted_stub` with zero missing-message gaps.
6. **Personal blocking:** Blocked member's `group_msg` is omitted from `group_messages` and never triggers `group_msg_received` or app wakes; replies citing the blocked message's `msg_fp` trigger no gap or catch-up retry; blocker's own messages still queue to the blocked member; blocked admin's membership events and retracts still apply.
7. **App grants & isolation:** Calls without `groups: true` fail; calls to another app's group fail; `group_add` rejects ungranted contacts; non-contact group members do not count against the raised contact limit and fail 1-to-1 `send`/`queue`; `group_invite_accept` and `group_accept_key_change` are refused on the app socket/provider and succeed only on the owner interface.
8. **Cross-implementation check:** A standalone Python reference script written from this spec must match Rust byte-for-byte on `M`, `text_commit`, `msg_id`, `signature`, `wire`, `stub`, retract validation, and pre-join catch-up eligibility across deterministic scenarios.

## 12. Decisions

- <a id="oq-1"></a> **OQ-1.** Use one shared deposit label per group and recipient.
- <a id="oq-2"></a> **OQ-2.** Sign the creating app’s channel in the membership create event.
- <a id="oq-3"></a> **OQ-3.** Keep a signed stub and discard blocked text and salt.
- <a id="oq-4"></a> **OQ-4.** Raise the contact limit from 16 to 32 per grant when E-7 is built.
- <a id="oq-5"></a> **OQ-5.** Allow 16 groups, with 256 messages, 256 stubs or tombstones, 1 MiB and 30 days per group, and 16 outbox records per group or 64 total.
- <a id="oq-6"></a> **OQ-6.** Allow 512 UTF-8 bytes and up to four 16-byte seen fingerprints.
- <a id="oq-7"></a> **OQ-7.** Delete cached text and salt on Android uninstall and retain membership and stubs.
- <a id="oq-8"></a> **OQ-8.** Use one peer per pull, one reply per 10 seconds per peer and group, and the batch, intake and buffer limits in §4.
- <a id="oq-9"></a> **OQ-9.** Return transport receipts for valid group payloads from blocked members.
- <a id="oq-10"></a> **OQ-10.** Queue all app group sends and retracts and return when saved.

## 13. Reconciliation with part 2c and build plan (7 December 2026)

This section compares the 4 December message design with the desktop and Android membership code at `c2303849a185d2d17d7bf0a91d16faf4fd9f5c2d`. The changes below are proposals for implementation. GM-Q1 through GM-Q5 identify choices for the owner.

### What still fits

- Sign once with the author's Identity v2 Ed25519 key and encrypt a separate copy for each eligible recipient. Keep one durable record per send or retract (D-11 K7). Keep the 25-member limit, the 512-byte UTF-8 limit and the four 16-byte message fingerprints.
- Keep membership and message history separate. Verify exact signed bytes, use the cited membership view for historical authority, and check current eligibility and local key decisions before exchange. Only current members can supply or request catch-up. A newcomer receives no automatic pre-join text. Removal cannot recall a delivered copy.
- Keep signed author and admin retracts, text-free proof for catch-up, hidden stubs for blocked authors, bounded retention and honest gaps. Keep the signed creating channel and Pathweft-only invitation and key decisions. Save every app send and retract before reporting success.

### Mismatches

#### GM-R1. Pinned contacts and group-only members use different paths (§§1, 3–4, 8, 10)

- **Spec says** — Every recipient uses ordinary pairwise messaging, including endpoint routes and mailbox where available.
- **Built system does** — Pinned contacts use the contact identity and personal session. Ordinary endpoint delivery can route through transit relays. Membership exchange ordinarily sends direct, never by mailbox. A group-only member uses the exact checked group identity, an owner-saved route in each direction, and a capability proof bound to each incoming direct Protected Link. D-32 supersedes the possible contact discovery path in D-30. The scoped protocol carries membership and session controls today. Invitation proofs are separate and confer no message access.
- **Proposed fix** — Route pinned-contact live copies through ordinary endpoint delivery, with the existing hop enforcement and GM-R5 for offline pickup. Keep message catch-up direct member-to-member. Give group-only copies a separate direct-only path through `scoped_authorized`, `has_scoped_route` and `scoped_transmit` in `node/scoped.rs`. Recheck exact identity and scope at receive, seal, write and retry. Group-only traffic cannot use discovery, transit forwarding, mailbox pickup or generic app text. A pinned contact whose exact replacement is pending or rejected receives no copy. See GM-Q1 for the message protection policy.

#### GM-R2. A saved route, message readiness and fan-out are distinct (§§1, 3, 7)

- **Spec says** — The send snapshot and first-flight list describe the recipients and their delivery state.
- **Built system does** — `group_show` gives owner-only `exchange` values and `members_without_route` for direct membership exchange. It excludes blocked and unapproved members from that count and reports inactive when the owner is no longer a member. A group-only saved route is opt-in and does not prove that the peer is online, has a reciprocal route, or has a usable session. A pinned contact with no direct route can still have an endpoint path.
- **Proposed fix** — Snapshot the other eligible exact identities without adding newcomers later. Keep a no-route member's row queued and unsealed until an eligible path appears or the lifetime ends. Use owner-only reason codes for route, Protected Links, proof, session and key readiness. Group-only delivery is always one hop; it does not inherit a larger route budget from the app. Keep the app's fan-out cost distinct from confirmed or attempted deliveries. Compute the queued protection warning conservatively and update it with the actual protection of each sealed copy. Keep `members_without_route` and its meaning unchanged.

#### GM-R3. Scoped sessions do not start like contact sessions (§§1, 3–4, 7)

- **Spec says** — Joining queues ordinary `Hello`s, a fallback first flight carries text, and a receipt can close the weak window.
- **Built system does** — Scoped exchange uses `SessionStore::lock_group` and requires the scoped peer's Hello key for a ratchet first flight. A proof or an incoming Hello alone is insufficient. The signed sealed format handles membership bootstrap and repair controls under D-32/D-34. After valid scoped ratchet traffic, bootstrap data is refused. With `forward_secrecy` off, only sealed membership exchange is available. Android currently starts its node with forward secrecy off.
- **Proposed fix** — Preserve contact session policy, including strict restart. Reuse scoped Hello, reset and reply machinery for group-only delivery. Identify reportable states for waiting for route, proof, Hello, session room or restart approval. Distinguish link encryption, a first flight and confirmed forward secrecy. Recheck after route-clear, eviction and restart. Clearing a route stops traffic while retaining an eligible scope. Losing authorization deletes the scope where the current rules require it. Require GM-Q1 before enabling group-only content.

#### GM-R4. Group and personal sessions share resources (§§1, 3, 8–9)

- **Spec says** — Pace group Hellos in batches of eight and repair each delivery independently.
- **Built system does** — Membership queue rows in `outbox.rs` share four live group batches per peer and leave 32 places free. Sessions, Hellos and restart/replay state share existing budgets with personal messaging. D-34 gives personal state priority and evicts group sessions in a fixed order. Under D-35 a scoped reset reservation must fit the shared four-live-per-peer bound and the 1,024-entry reset table. Pinned contact reservations keep their existing rules.
- **Proposed fix** — Reuse peer-wide locking, admission and reset accounting. Keep message fan-out in its own store and leave membership control reserves intact. A full session store defers the affected row. Reset or orphan recovery touches only matching live rows for that peer and session scope, including contact-path rows that use that peer's personal session. Preserve the original inner delivery ID and lifetime while resealing with a new envelope ID. Avoid reopening cancelled, expired, retracted or unauthorized work.

#### GM-R5. Contact mailbox targets and group labels are separate (§§3–4, 6, 8, 10)

- **Spec says** — One shared label per group and recipient, sent privately in `group_mailbox`; a group-only sender may deposit directly at the relay.
- **Built system does** — E-33 `contact_mailbox` and `mailbox/drops.rs` track signed, ordered set/clear for pinned contacts only. Manual wins, manual clear suppresses learning for use, and lost ordering means manual-only. A learned direct relay needs Protected Links and the local address policy. Configured discovery still requires provisioning. Scoped packets require a live proof at the endpoint, which mailbox pickup cannot provide.
- **Proposed fix** — Keep D-17's shared group label for eligible pinned-contact delivery. Give `group_mailbox` its own authenticated group-and-recipient binding and ordered set/clear state. Reuse E-33's relay authentication, address policy, ordering and stale-target retry safeguards. Confirm a label at the relay before advertising it. Stop use of a withdrawn label, revoke it at the relay, and rotate on removal under the same limits. If revocation or allocation fails, report offline delivery unavailable. Groups and personal labels share 16 labels per mailbox and 128 per relay. Group label traffic does not go in the contact M1-to-M2 mapping or issue a pickup credential. Keep 8 waiting per label, 32 per mailbox and 128 per relay. Six failed direct tries and the 24-hour unaccepted-deposit window are the D-18 starting point. Keep one automatic deposit per delivery, its original ID, hops and lifetime. Relay acceptance and pickup are distinct from a member receipt. A group-only peer has no mailbox path. When a group label is absent, wait for live delivery or member catch-up. Leave E-33 personal labels for personal copies. Leave existing contact targets and E-37 status independent.

#### GM-R6. Blocking the supplier differs from hiding the author (§§4–6, 11)

- **Spec says** — Save blocked authors as stubs, still send group copies to blocked members and receipt valid direct group copies from them.
- **Built system does** — E-14 refuses ordinary work, D-21/E-34 suppresses `SessionAck`, and E-35 stops cached and newly minted receipts after a block. D-24 keeps direct membership/session work stopped and permits signed history through other members. Blocking a group-only peer removes its route, proofs and scoped session. The 2c design explicitly preserves D-17's future group-message rule. Current direct admission cannot implement that rule as written.
- **Proposed fix** — Separate authenticated supplier from signed author. From an eligible supplier, validate a blocked author's message or retract normally, retain a hidden stub for text, and apply authorized retracts without exposing the blocked actor to apps. Preserve hidden stubs after unblock. A stub held only because of a personal block cannot be served as retract proof. Keep all ordinary blocked-contact gates, including duplicate receipt, query, reset and ack paths. Keep shared label handling separate from revocation of a personal label. Resolve the direct delivery and receipt conflict in GM-Q2 before exposing any blocked-peer exception.

#### GM-R7. Message payloads need their own dispatch and support signal (§§2, 4, 11)

- **Spec says** — Define `group_msg`, `group_msg_have`, `group_msg_want`, `group_msg_sync` and `group_mailbox` under the normal envelope.
- **Built system does** — `Payload::GroupEvents` and `Payload::GroupHave` in core and their `Inner` forms already serve the membership log. `ScopedGroupKind` has signed discriminators 0–7; `ScopedGroup::verify_payload` and `verify_inner` have explicit allowlists. The receipt query type is `ReceiptRequest`. A successful proof or a membership summary says nothing about group-message support.
- **Proposed fix** — Add the message family as distinct typed payloads. Keep existing discriminators and strict decoding. In scoped ratchet data require the same group in the signed wrapper, authenticated session and inner message. Allow only the explicit message family selected for that path. Use an authenticated message capability independent of membership version. Older peers remain membership-compatible. Leave a copy pending or unconfirmed when support is unknown. Measure real maximum plain, personal first-flight, established, scoped, hop, receipt and mailbox packets, with worst-case JSON expansion. For oversized retry wrappers, use the proven original-packet retry where the transport permits it (D-23).

#### GM-R8. Membership summary version and cursor already exist (§4)

- **Spec says** — Add `version_hint` and the `after` cursor to `GroupHave`.
- **Built system does** — `Group::summary` in `groups.rs` sends hint 1 with count, digest, up to eight full event IDs and a zero initial cursor. `validate_group_have` rejects zero hints and accepts 1 through 255. `node/groupnet.rs` advances the per-peer cursor, wraps once and resets it for a new session.
- **Proposed fix** — Reuse `GroupHave` to repair membership evidence. Keep the hint about membership version only. Keep the message tips, sequence pages and targeted pulls separate from `GroupHave`.

#### GM-R9. Truncated membership tips cannot prove a message's full send view (§§2, 4–5)

- **Spec says** — Take the eight smallest 8-byte childless event prefixes when the log has more than eight tips, then recompute the cited view to prove eligibility.
- **Built system does** — Part 2b already needed pages when the log had more than eight tips. `group::resolve` resolves supplied events and `Resolution::next_parents` selects event parents. Neither recovers branches omitted from a message's signed tips. A dropped branch can contain an add, removal or role change. The resolver also needs ancestry and a checked identity. A short prefix can match more than one event.
- **Proposed fix** — Require complete checked ancestry, a unique prefix match and exact keys. Missing or ambiguous evidence claims no message ID and gets no receipt. Check the author's intended view before signing. Verify the recipient's membership at that view before direct send, receive and catch-up. Use the active admission of a rejoined member so an old period of membership does not grant interim history. Use GM-Q3 to settle representability. Membership repair can supply evidence but cannot replace it with the current member list.

#### GM-R10. Message catch-up needs its own bounded work (§§4–5, 8)

- **Spec says** — Exchange message tips and watermarks, pull from one peer, and apply message intake limits.
- **Built system does** — Membership intake already has separate allowances for batches and summaries (64 each per supplier/group/hour), 10-second answer spacing, a completed-answer cache of 64 and a saved 256-supplier-row cap. Repair uses the owner identity inside that cap, gives way when a supplier needs the place, and cannot start a session or catch-up. The membership waiting area and D-26 owed events are for membership events.
- **Proposed fix** — Keep those quotas and files intact. Within the D-17 message budgets, use bounded authenticated message counters and cursors for currently eligible peers, and expire or remove their state when the scope ends. A pending message can trigger ordinary `GroupHave`; it cannot borrow repair authority, become a membership waiting copy or consume an owed event. Authenticate the requester and filter summaries and replies by eligible history before exposing author, sequence or fingerprints. Tie replies to an outstanding pull, bound range work and paginate to avoid the eight-tip stall. Keep the three-item, 1,560-byte, 10-second and 128-frame limits. Keep the separate 32-message/64 KiB waiting buffer and seven-day expiry. Apply the 20-malformed/hour threshold and one-hour pause before buffering. A valid live copy must authenticate its author as the direct sender of the endpoint envelope; only sync permits a different supplier. Make partial replies advance deterministically and treat unavailable ranges the same across pre-join, unknown and evicted items. Ask before adding or raising a resource ceiling.

#### GM-R11. Gaps, retract proof and replay need distinct states (§§4–6, 8–9)

- **Spec says** — An unavailable parent can be treated as pre-join, and a simple marker avoids gaps or repeat pulls after retract or blocking.
- **Built system does** — Step 5 distinguishes actual missing membership IDs from an apparently gap-free local view. Pruning can lose ancestors. Message availability or a sender's silence cannot prove when content was sent. The membership resolver supplies roles only where the required signed evidence survives.
- **Proposed fix** — Distinguish a proven pre-join boundary, an unresolved post-join gap, a reserved but unused sequence, retained hidden/forgotten stubs and retract proof. Unknown absence alone gets a bounded retry and honest gap. Check both signed headers and histories, group and target binding, authorization of the retract and requester eligibility before serving or accepting a stub. Apply an early admin retract without revealing later text; a non-admin's early retract remains pending until target authorship is known. Keep pending retracts inside the 256-stub/tombstone and 1 MiB budgets; the proposed 64 is a partition inside those limits. Recheck at reply and retry so a retracted target is never newly served or automatically retried as text. Mark previously written copies as beyond recall. Use GM-Q4 for behavior after all local suppression evidence expires.

#### GM-R12. Group message files must join the existing group lifecycle (§§3, 8–9)

- **Spec says** — Use `<control>.groups/<group_id>/membership.json`, `messages.json` and `outbox.json` under a cap on active and pending groups.
- **Built system does** — `groups.rs` uses `<control>.groups/<group_id>.json` for membership v1. `groups/admission.rs` uses private `<control>.groupstate.json` v2 (reads v1), with 16,384 key decisions and a 6,298,112-byte read bound. Saved routes v1 and invitation staging v2 live separately. Every kept group ID counts, including left, removed and unreadable state. Pending reservations count within 16 distinct IDs, with 8 pending and a separate 8 closed invitations. Public relay startup refuses retained personal group state.
- **Proposed fix** — Keep membership paths and groupstate format. Place companion files under private identity-bound storage keyed by the same admitted ID. Count orphaned or unreadable companions until recovered or explicitly forgotten. Integrate startup reconciliation, backups, forget and public relay checks. On leave or removal, stop network access and classify retained data under the same group ID. Keep 256 messages plus 256 stubs/tombstones within 1 MiB per group, up to 30 days, and at most 16 group outbox records per group / 64 across the node, with 1 MiB per group outbox. Measure full serialized files including committed recovery material. Scope pruning to message records. Apply the §9 clock floor and 24 hours of running-time grace for age pruning, with count and byte limits always active. Preserve the explicit membership-forget policy and D-29's treatment of already-queued membership copies.

#### GM-R13. Receipts and committed dispatch span existing stores (§§3–4, 9)

- **Spec says** — Save a per-group receipt slot beside the message, commit the session, and mint and save the receipt; retry through normal outbox machinery.
- **Built system does** — Sessions v6, normal outbox v15 and group receipts v2 already encode scopes. `node/groupnet.rs` has a bounded durable membership receipt cache. The existing scoped secure receive commits its session and can send a `SessionAck` before it dispatches membership data. Current receipt lookup and confirmation do not cover the proposed group message outbox.
- **Proposed fix** — Keep message receipts logically separate from membership and personal confirmations. Match exact peer, group, path/scope and stable delivery ID, with envelope IDs for replay recovery. Reuse bounded persistence patterns and avoid a second unrestricted receipt cache. Commit verified content or a hidden stub and recoverable delivery evidence before committing the ratchet and emitting any acknowledgement or receipt for the message. Use a recoverable send commit for sequence, local copy and outbox record so restart cannot report a partial send as queued or release a ciphertext twice with a reused key. Recheck authorization on duplicates and `ReceiptRequest`. Read existing file versions and introduce a version only where the serialized contract changes. Fault-test each durable boundary and block/forget races. Avoid holding the group, routes and block-list locks together.

#### GM-R14. The eight-copy window and finish rules conflict (§3)

- **Spec says** — Keep each sealed packet through `unconfirmed`, cap sealed or transmitting deliveries at eight, and avoid starving online members. It lists `unconfirmed` both as retryable and as terminal for forgetting.
- **Built system does** — The ordinary outbox distinguishes active recovery from deletion at the operator's request. Membership rows expire or finish and clear themselves. Message fan-out can need 24 deliveries and has a separate record.
- **Proposed fix** — Preserve an eight-copy per-group sealing/transmit window. Release a cached packet after its bounded query/redelivery round if it would otherwise occupy the window indefinitely. Keep the stable delivery ID, retry state and signed source record. When retrying a released packet, use a fresh saved ratchet step with the same delivery ID and deduplicate at the receiver. Round-robin eligible work across records and peers. Treat unconfirmed as retryable until expiry or explicit forget. An allowed forget stops future recovery, whereas cancel affects only rows that have never written. Clear packets and deposit attachments on terminal transitions. After learning a removal or key refusal stop all future writes, including retries of already transmitted copies.

#### GM-R15. App status is already deployed with a narrow contract (§7)

- **Spec says** — Apps request `groups: true` in `request_access` and learn it in `access_status`; app list and member views may expose operational group information.
- **Built system does** — D-39 grants the permission through the owner only, off by default. Desktop `pathweft apps groups` and Android's Groups switch set it. `group_status` is paged and returns only `group`, `name`, `owner_is_member` and `key_approval_needed` for the app's signed channel. The same checked log and key decisions give the same reply regardless of a personal block. D-40 defers advertisement to E-17 and omits the permission from `access_status`. The Android provider already forwards status through the Rust bridge and rechecks the grant before returning.
- **Proposed fix** — Preserve `group_status` and introduce separate authenticated message operations for `group_send`, `group_retract`, `group_messages`, `group_message_read`, `group_message_forget` and the group-outbox operations. Check current permission, signed channel and operation-specific membership/role on every call, with a final check at commit or return. Page message and outbox reads. Present fan-out cost, delivery and protection warnings without exposing block flags, route data, labels, invitation rows or other apps' IDs. Keep owner status richer. Use E-17 for public SDK advertisement.

**Desktop implementation (15 December 2026).** The [app socket and CLI](app-interface.md#sending-and-managing-a-desktop-group-message) check the current grant in the group transaction before making room for a new send, signing or saving it. A retraction requires a visible, unretracted message as well as author or admin authority. The delivery record is saved before `queued: true` is returned. Cancel and outbox forget use the owner's delivery-state rules under the same permission and membership checks.

**Android implementation (15 December 2026).** The [provider](app-interface.md#group-operations-on-android-15-december-2026) offers the same operations for groups of the verified package. Both transports share one path in the node and give the same replies. Kotlin keeps the Android grants, so the node cannot check them at commit: the provider checks approval and the Groups switch right before the call and again before it answers. A write already running when the permission ends can finish; its answer is withheld.

**Repair after an interrupted save.** The private version 1 message store now includes `delivery` (`lifetime_ms`, `hops`) on the sender's own items only when the settings differ from the defaults. Older files load with the defaults; older builds refuse a file containing the optional field. This local field is not signed or sent. When a saved item has no outbox record yet, repair uses the saved limits and the item's original local time, where available. The worker applies expiry before choosing a copy to send. The existing outbox file, frame and record limits still apply.

**Local removal.** `group_message_forget` on the desktop app socket removes a visible chat row, including a retraction placeholder. The owner's equivalent is `group forget-text`. The existing owner socket request `group_message_forget` still operates on the outbox only. The node first cancels any remaining deliveries and clears the outgoing body and cached packets on disk, so an older build cannot retry them. If interrupted here, the chat row may still be visible and the owner can repeat the removal. The history save replaces the body with a hidden signed stub, preserving any real retraction mark. The stub stops restart repair, live retries and catch-up of the text. Startup and live admission also repair a stale outbox left by an earlier history-first save. The existing limits, eviction floors and receipt rules apply.

#### GM-R16. App additions require consent, and the contact limit exists in two registries (§7)

- **Spec says** — Apps use `group_add` for granted contacts, get invitation/key-change notices and may inspect group-only members. Raise the grant contact limit to 32.
- **Built system does** — Desktop owner `GroupAdd` writes an add directly. The built consent path is `GroupInvite` plus acceptance and publication of the exact add. D-39 keeps invitation notices on the invitation interface. A group-only identity cannot pass the personal send grant. Rust `apps.rs::MAX_CONTACTS_PER_APP` and Kotlin `AppAccessRegistry.MAX_CONTACTS` are both 16.
- **Proposed fix** — Use the invite flow for app-initiated adds, with a current granted pin and admin authority. Keep the owner log tool separate. Never expose app accept/decline/key approval, route mutation or repair. A scoped member view, if exposed with the message operations, can identify members within that group only. Apply the decided 32-contact cap in both registries and their approval UI/CLI paths. Keep the 16-app and 64 KiB Rust registry bounds, prove that full legal grants fit, and preserve existing approvals. If the byte bound cannot fit, return to the owner. Add any needed app create or membership-change requests separately under the same grant and signed channel, using the normal role checks.

**Desktop implementation (15 December 2026).** An approved app with Groups can create a group in its signed channel and invite one of its approved, pinned contacts. Creation checks the grant before the first reservation and holds it through the log save. An invitation is a proposal, not a membership write. Pathweft validates the grant, pin, block, membership revision, signed channel and admin role before saving it. Only the recipient's own confirmation can publish the proposed addition. Both registries now allow 32 contacts per approval; the group limit is still 25 members. Android apps use the same creation and invitation path, with the contacts of their own approval.

#### GM-R17. Android has owner screens and a protected provider already (§7)

- **Spec says** — The Pathweft owner can see and manage all groups, and app uninstall drops group text while preserving membership and stubs.
- **Built system does** — `GroupsActivity`, `GroupDetailActivity`, `GroupsUse.kt` and `NodeController` already handle owner browsing, invitations, key review and confirmed Forget. These screens do not send messages. `AppAccessProvider` and the Rust JNI bridge scope requests to the verified installation/channel. The existing uninstall cleanup is for the app inbox. Android can miss an uninstall event (E-15/E-17).
- **Proposed fix** — Add the message operations to the provider and bridge while keeping compose and read in the owning app. Use the existing owner screens for membership and safe diagnostics. Keep 64-character display and 64-page screen bounds. On an observed uninstall, remove cached text and salt from message records and any outgoing source record or cached packet that could later disclose it. Keep membership and stubs, revoke app access and stop pending text sends. Preserve privacy across reinstall and signer change. Hidden content and control traffic never wake the app. Reuse the content-free wake policy if the platform already supports it and record any missing SDK or uninstall detection work. E-36 and E-37 are independent owner-screen follow-ups.

**Implementation (15 December 2026).** The message operations are in the provider and bridge (GM-R15, GM-R16). On a reported uninstall Pathweft drops the app's approval and asks the node to `group_forget_app`: for each group signed for that channel, also one the person has left, it cancels and scrubs the outgoing copies first and then replaces every stored body with its signed header in one save. Pending retractions are still delivered. The request is saved first and repeated until the node confirms it. Every group is tried. A failed save is an error, so Pathweft asks again. A file that cannot be read is only counted (`unreadable`), because asking again would not help and could later erase the text of a new installation; the waiting copies of a group with an unreadable history are still erased. A new installation that asks for access while a record of an older one exists, also a revoked one, triggers the same cleanup, since Android has not reported that uninstall yet. It gets no other answer before a waiting cleanup has run, and a report that arrives after its approval is ignored. A signing key changed by an update in place needs a new approval but erases nothing. Not built: wake (E-8), the public SDK and `<queries>` (E-17).

#### GM-R18. Evidence and metadata claims need to match each transport (§§10–11)

- **Spec says** — The relay sees ordinary encrypted packets, the size arithmetic fits common paths, and there is no group code yet.
- **Built system does** — Membership, consent, proof, sessions, status and Android owner views already have source and test evidence. The recorded scoped size tests measure membership traffic. Group message packets and stores are new. A protected relay still sees the endpoint metadata for its path; group labels correlate deposits, and fan-out timing can correlate live copies.
- **Proposed fix** — Carry those existing tests forward and measure actual message fixtures for each selected path. Explain the group-only route's direct link exposure, contact transit metadata and mailbox correlations separately. Report local node, emulator and physical-device results at their actual scope. Keep S-27 review and E-32 timing work visible.

### Build plan

1. **Settle delivery policy and pin the wire format**
   - **Scope.** Resolve GM-Q1 through GM-Q5 with the owner (GM-Q3 and GM-Q4 first; see the order below). Write the per-path authorization, block and protection rules, per-request schemas and the size/failure behavior. Verify existing membership and invitation interoperation before enabling message support.
   - **Files.** `docs/group-messages-spec.md`, `docs/groups.md`, `docs/app-interface.md`, `crates/pathweft-core/src/lib.rs`, `secure.rs`, `scoped_group.rs` and `crates/pathweft-node/src/size_bounds.rs`.
   - **Tests and evidence.** Record the decisions and per-path packet budgets. Run the D-23/D-26 membership checks and step 5 repair/status checks on an idle host. Include cursor wrap and reset, owed publications, persisted receipts, original-packet retry, and repair without outbound exchange.
   - **Unblocks.** Implementation of independently testable codecs and stores.
2. **Build signed items and private storage**
   - **Scope.** Implement canonical signed messages, retracts and stubs; historical authority; group admission, expiry and durable send/receive state. Keep per-group work bounded and leave membership v1 intact.
   - **Files.** `crates/pathweft-core/src/group/`, `crates/pathweft-node/src/groups.rs`, `groups/admission.rs`, new node group message storage modules and the existing private storage helpers.
   - **Tests and evidence.** Compare fixed vectors against an independent Python reference, following `scripts/group_membership_reference.py` as a precedent. Cover authorization with missing or ambiguous ancestry, fork limits, clock and expiry cases, maximum physical stores, older files, owner mismatch, permission and symlink refusal, forget/public-relay behavior and crashes at each commit boundary.
   - **Unblocks.** Local group send and verified remote intake.
3. **Build desktop live delivery and the owner CLI**
   - **Scope.** Add separate fan-out, direct contact delivery, ordinary pinned-contact routing where permitted, and authorized direct scoped delivery. Wire stable IDs, missing-route waits, group-only proofs, retries, receipt queries and session repair. Add owner CLI send, message and outbox inspection, cancel and forget.
   - **Files.** `crates/pathweft-node/src/node.rs`, `node/groupnet.rs`, `node/scoped.rs`, `sessions.rs`, `outbox.rs`, `size_bounds.rs` and `crates/pathweft-cli/src/groups.rs`.
   - **Tests and evidence.** Drive local multi-node tests including a full 24-recipient snapshot, offline peers ahead of online ones, route add/clear and restart, old peer, blocked/removed/replaced peer and exact-scope receipts. Cover lost receipts, retransmission and re-encryption with the personal session under load, limits and measured frames. Check status/sweep lock ordering and E-32 regressions with evidence from idle office-linux or idle M1.
   - **Unblocks.** Desktop live sending with inspectable per-copy state.
4. **Build catch-up, retract and blocked-author intake**
   - **Scope.** Add message summary, pull and sync, pending membership verification, gap reporting, stub/retract handling and the selected direct-block policy. Apply the same checks to all receive and recovery entry points.
   - **Files.** `crates/pathweft-core/src/group/`, `secure.rs`, `scoped_group.rs`, `crates/pathweft-node/src/groups.rs`, `node/groupnet.rs` and the group message modules.
   - **Tests and evidence.** Cover quiet reconnect after seven days, unresolved and recoverable gaps, incomplete ancestry, a join and rejoin, malformed storms, 256-row membership/repair pressure, pagination and every retract arrival order. Assert no text leakage through pre-join summaries, superseded retries, hidden authors or invalid retract proof. Capture actual bounds and state transitions in the desktop report.
   - **Unblocks.** Reliable history and moderation independent of the mailbox.
5. **Build shared-label mailbox delivery for pinned contacts**
   - **Scope.** Add group label issuance, signed advertisement and withdrawal, and eligible contact deposits. Keep scoped traffic and membership controls off the relay mailbox. Integrate target validation and drop-off lifecycle.
   - **Files.** `crates/pathweft-core/src/contact_mailbox.rs` for existing patterns, `crates/pathweft-node/src/mailbox/`, `node.rs`, the group outbox module, `size_bounds.rs` and owner CLI diagnostics.
   - **Tests and evidence.** Use two members and a relay for offline deposit and pickup, capacity refusal, label rotation, a lost relay reply, superseded and withdrawn addresses, restart and revoked labels. Check scope and block behavior on pickup, Protected Links and unprovisioned discovery, E-33 isolation, one deposit per delivery and endpoint receipts. Record relay behavior separately from endpoint confirmation.
   - **Unblocks.** Offline copies for eligible contact paths.
6. **Expose desktop app operations and the 32-contact grant**
   - **Scope.** Add channel-bound message and outbox operations using the owner-set groups grant. Where app invitation initiation is needed, route it through the consent flow. Apply the decided grant limit in the Rust registry and desktop approval path. Retain the D-39 status contract and E-17 advertisement boundary.
   - **Files.** `crates/pathweft-node/src/apps.rs`, `node.rs`, `crates/pathweft-cli/src/apps.rs` and `docs/app-interface.md`.
   - **Tests and evidence.** Use two grants with different signed channels. Exercise switch off and concurrent revoke, incorrect group/message IDs, owner-only confirmations, member versus admin retracts, saved return values, protected warnings, pagination and 16/32/33 contact cases. Verify old approvals, whole-registry size and ordinary send/queue isolation.
   - **Unblocks.** A stable node contract for Android integration.
7. **Integrate Android and verify on office-linux**
   - **Scope.** Extend the Rust JNI bridge, signed-package provider, Kotlin grant registry and approval UI. Reuse existing Groups screens for owner tasks, preserve their paging, and implement uninstall cleanup. Apply GM-Q1 to Android session support and keep settings and UI truthful. Use the probe or other authorized app to exercise sending and reading.
   - **Files.** `crates/pathweft-android/src/lib.rs`, Android `AppAccessProvider.kt`, `AppAccessRegistry.kt`, `AppGroups.kt`, `NodeController.kt` and related app access, owner-screen and test files, including `PackageRemovedReceiver.kt`.
   - **Tests and evidence.** The coordinator builds and runs native bridge, JVM, targeted provider/UI, full instrumented suite and the approval demo on office-linux in `~/.local/share/pathweft-android/`, using pw37. Use a second node for consent, queued send, received text and retract/catch-up. Verify restart, mailbox pickup where available, blocked wake suppression, switch off/revoke, signer change and uninstall/reinstall. Record the chosen group-only policy in the run. Keep physical phone and router-free evidence separate.
   - **Unblocks.** The Android group-message checkpoint and the security review with concrete desktop and emulator evidence.

### Owner questions

#### GM-Q1. Keep D-32: no group message text without a scoped ratchet session?

- **Already decided.** D-32 says group-only paths carry membership data only, "no message text or app data before scoped sessions", and D-34 ties scoped sessions to the existing `forward_secrecy` switch.
- **What that means today.** `forward_secrecy` is on by default on the desktop and on Android since E-42 (14 December 2026, built, waiting for review; it was off by default and hard-coded off on Android when this was written). A member who joined by a PGI1 invitation and is not a pinned contact can exchange group messages only when both nodes run with `forward_secrecy` on, so with the defaults Android members can message them too; an owner who switched it off is limited to pinned contacts again. Pinned contacts message each other as today.
- **Options.** (a) Keep D-32 as decided. (b) Change D-32 to allow message text over the sealed scoped format when no ratchet is available, with a permanent refusal of sealed text after the first valid ratchet packet. That matches the protection of an ordinary one-to-one message with `forward_secrecy` off, but it is a change to a security rule the owner set.
- **Recommendation.** (a) Keep D-32. Revisit with D-1 (forward secrecy on Android) rather than here.
- **Reason.** It is the owner's security rule, and (b) adds a second text path to test and review. The cost is visible: group-only messaging waits for forward secrecy.

#### GM-Q2. Keep D-6 and D-17: blocked members still get the blocker's group text, and their valid group copies get a transport receipt?

- **Already decided.** D-6 keeps a blocker's own group text visible to fellow members, including the blocked member. D-17 (OQ-9) sends a transport receipt for a valid group copy from a blocked member and keeps only a text-free stub. The 2c design (decision 4, D-24) kept both rules on purpose for group messages.
- **Why it comes up.** The built E-14, D-21 (E-34) and E-35 rules refuse almost everything direct from a blocked contact: no receipts, no session acks, no session work. Keeping D-6/D-17 needs a narrow exception for typed group-message copies and their receipts, written and tested separately from those gates. Blocking a group-only member deletes its route, proof and scoped session (D-24), so that member can only get the blocker's text through another member's catch-up.
- **Effects in plain words.** Under (a) the blocked member can still read the blocker's group messages and sees them confirmed; they cannot tell they are blocked from that. Under (b) the blocked member stops getting the blocker's messages directly; they get them later through other members, and the blocker's copies to them stay unconfirmed until they expire, which the blocked member may notice.
- **Options.** (a) Keep D-6/D-17 and build the narrow exception for pinned contacts. (b) Change D-6/D-17 so direct group delivery and receipts stop across a block, as the 4 December child draft proposed.
- **Recommendation.** (a) Keep the decided rules, with the exception limited to typed group-message copies and their receipts from pinned contacts. Ordinary text, membership work, personal receipts and session acks stay blocked.
- **Reason.** A personal block is meant to hide someone from you, not to silently cut them out of a group they are still in; leaving or removing them is the group-level tool (2c decision 4).

#### GM-Q3. A send when the membership history has more than eight open branches

- **When it happens.** Each membership event names at most 8 parents (`MAX_PARENTS`, `group/event.rs`). Branches open when admins change membership at the same time without seeing each other. More than eight open at once needs more than eight concurrent changes, which is rare in a group of at most 25.
- **What clears it.** There is no "merge" event: only a new membership change (add, remove, promote, demote, leave) joins open branches, at most eight per event (`Resolution::next_parents`). A quiet group stays in this state until someone changes membership.
- **Options.** (a) Defer sends and retracts in v1 with an owner-visible reason; the owner or an admin clears it by making any membership change (possibly several). (b) Approve a new signed view format that can name more branches, with its proof budget, before group messages ship. (c) Add a signed "merge" membership event (no change, only parents): a membership format change that needs the Python reference and E-13 versioning.
- **Recommendation.** (a) for v1, and record (c) under E-13 as the clean fix.
- **Reason.** Sending against eight arbitrary branches can leave out a removal and reach the wrong people. The case is rare and has a manual way out.

#### GM-Q4. What should happen to a delayed valid copy after its local suppression evidence has been pruned?

- **Options.** Fail closed for old or ambiguous sequences using a bounded durable history floor, accepting that a legitimately late copy can become unavailable. Or keep proof for a longer window with a separately approved retention and space budget, then fail closed if the proof is gone.
- **Recommendation.** Fail closed for ambiguous old sequences. Use the existing per-author watermark concept inside the approved byte/count ceilings. Show an unavailable gap when the proof is gone.
- **Reason.** Forgetting a bounded proof should not make retracted or hidden text visible again. The trade-off is a real limit on late recovery and should be visible to the owner.

#### GM-Q5. Who gives way when group labels and contact labels compete for a mailbox's 16 labels?

- **Decided so far.** Group and personal labels share the existing limits of 16 per mailbox and 128 per relay (`MAX_LABELS` in `mailbox/store.rs`), and a group without a label falls back to live delivery and catch-up (D-17 OQ-1). Nothing says who gives way. With up to 16 groups, groups could take every label and leave none for contacts.
- **Options.** (a) Groups may use at most 8 of the 16 labels, so contacts always keep 8. (b) First come, first served. (c) Contacts first: issuing a contact label revokes a group label when the mailbox is full.
- **Recommendation.** (a) A fixed split of 8 for groups. It raises no limit, keeps personal offline delivery safe, and is easy to explain. A group past the split uses live delivery and catch-up, as already decided.
- **Reason.** (b) lets groups starve personal messages; (c) makes group labels disappear without warning.

#### Order of the owner questions

GM-Q3 and GM-Q4 fix the signed message layout and storage, so they gate build step 2. GM-Q1 and GM-Q2 gate steps 3 and 4. GM-Q5 gates step 5. Step 2 can start once GM-Q3 and GM-Q4 are answered.

### Step 2 as built (7 December 2026)

Signed items and private storage, desktop only: no network delivery, CLI, app operations or Android. No limit and no file format version changed.

- **Core** (`crates/pathweft-core/src/group/`): `message.rs` has the exact encoding and strict decoding of §2 (message, retract, text-free stub, ID, fingerprint, text commitment, Ed25519 signature with the `pathweft/group-msg/v1` domain). `view.rs` has the cited membership view (unique 8-byte tip-prefix match among held events, complete ancestry, exact keys), the send tips, the D-41 deferral (more than 8 open branches, or an ambiguous prefix, defers a send or retract) and retract authority (author, admin, or "needs target" for a non-admin whose target is not held yet). `message_tests.rs` has the core tests and fixed hex vectors.
- **Node** (`crates/pathweft-node/src/groups/`): `messages.rs` is the store (one file per group, sealed at rest, version 1, `deny_unknown_fields`: `version`, `owner`, `group`, `next_seq`, `floors`, `records`; a record has `kind` (`message`, `stub`, `retract` or `pending_retract`), base64 `signed`, optional base64 `sealed`, `arrival`, `received_at_ms`, `hidden` and `retracted`). `messages_api.rs` has the locked entry points on `Groups` (`message_send`, `message_retract`, `message_intake`, `message_intake_stub`, `message_entries`, `message_served`, `message_expire`) and the lifecycle helpers. The text and salt are sealed with `seal_at_rest`, bound to the group and message ID; a blocked author's message and a message retracted before it arrived are stored as stubs with no text.
- **Limits** (as in §8; none raised): 256 messages plus 256 stubs/tombstones and 1 MiB per group; 64 pending retracts inside the stub budget; at most two distinct items per (author, seq), the second reported as a conflict and a valid third dropped but still given a transport receipt; the 65th pending retract refused (no waiting retract is evicted); 30-day age pruning only with a set clock (at or after the §9 clock floor) and after 24 hours of running time; the count and byte limits are always active and evict the oldest record first.
- **Watermark (GM-Q4, D-41).** When a record is evicted or expires, `floors[author]` rises to its sequence number. A copy at or below the floor that is not held is refused as unavailable, so a pruned retract, hidden stub or message cannot bring text back. A retracted message keeps its own mark, so pruning the retract does not resurrect it. The floor map holds at most 1024 authors (the membership event bound), which keeps the worst-case file under 1 MiB.
- **Send (GM-R13).** The next sequence number is saved before anything is signed, then the item is saved; a crash between the two leaves a gap, never a reused number. A write that fails after its rename (the folder sync failed) counts as saved for received items when the file matches, and as NOT saved for the number reservation and the item the owner is about to release, so a released number is never reused after a power cut. A deferral writes nothing and uses no number.

**Deviations from §9 and §13, with reasons.**

1. **Location.** The store is `<control>.group-messages/<group_id>.json` (folder 0700, file 0600), not `<control>.groups/<id>/messages.json`. Reason: GM-R12 keeps membership v1 paths and groupstate unchanged, and the existing `.groups` folder scans, its file count and its public-relay count need no change. A store whose group has no membership file is added to the held groups at start, so it counts in the 16-group limit and `forget` removes it. Startup reconciliation removes the temporary files of interrupted writes (not the stores). The public-relay start check counts the stores and names them only when the node keeps one.
2. **Format.** JSON with base64 fields, like the other private stores, not a binary format.
3. **Retracted stubs.** `intake_retracted_stub` (a stub together with the retract that covers it, for catch-up) is already built, ahead of the step that uses it.
4. **Not yet done:** pre-join boundary and gap-report states beyond the floor refusal, the outbox and fan-out, the expiry timer, and per-message forget.

**Review fixes (7 December 2026).**

- **Done.** A copy of a held item earns a receipt only after its view, key and signature check out and its signed bytes match the held ones (messages, retracts, and both parts of a catch-up stub). A catch-up stub whose retract names another message is `invalid` (after both signatures), not `malformed`. A personal block hides a stub on both ways in (a retract's mark is kept). The arrival counter is checked, and a file that would overflow it is refused. `History::with_prefix_len` exists only for tests (`test-support` feature). Cross-check: the five class C readings are settled (C1 the Rust reading, C2 to C5 the Python reading) and 109 of 123 scenarios matched exactly (the other 14 are class D). With the tip selection below there are 130 scenarios and 116 match exactly; the same 14 are class D.
- **Citing only accepted tips (finding): done below.** Citing every childless held event let nine junk leaves defer every send for good, and citing only the accepted tips is not equivalent (a rejected senior still shields an older event from its junior's attack, resolution round two; core test `leaving_rejected_events_out_of_the_cited_set_can_change_the_membership`, fixture `finding-s29-seen-by-remover`). The send now picks its tips by checking the result; see "Which tips a send cites".
- **Known limits.** An evicted early admin retract no longer protects a target that arrives later (only items the node held are protected). A forward clock jump of more than 30 days permanently raises floors (the same property as E-15). `prune` re-serialises inside its byte loop (bounded, O(n²) in the record count). Plaintext copies are not zeroised in memory. A copy of a held item whose cited membership view can no longer be resolved (a cited event was evicted) gets no receipt, so its sender retries until the copy expires; the Python reference does not model membership eviction. When more than 1024 authors' watermarks are kept, `evict` drops the lowest one and that author's old items can be accepted again as new: this contradicts the D-41 (GM-Q4) promise for that author only, and cannot happen in a group of at most 25 members without many colluding admins.

#### Carried to step 3

Re-check the block list before emitting to an app or sending a receipt. Apply the message frame rate limit before membership resolution. Gate retracted text in the app API. A removed member can back-date items by citing an old view, and a relaying member can inject them through catch-up (owner question in step 3). Forget then rejoin restarts `next_seq` at 1 (owner question in step 3).

#### Which tips a send cites (7 December 2026, as built)

**Rule.** A send cites tips that give a receiver the same membership the sender holds: the same members, the same roles and admins, and the same admission event (so the same key) for every member. The check is a real resolution, so a cited set is never guessed:

1. Resolve everything held. The starting set is the *accepted open branches* (accepted events that no accepted event names as a parent), the same events an honest membership change cites. More than eight of them defers as before (D-41, reason `too_many_open_branches`).
2. If no locally valid event was rejected, that set is the answer. No trial is needed.
3. Otherwise resolve the closure of the accepted set once. If members, admins and admission events equal the full result, cite it. This is the normal case: a removed admin's late events, however many, change nothing.
4. If they differ, some rejected but locally valid events must be named. Only events below an event the two results disagree about can matter, so the search looks there first: remove or demote events whose author and target swap an accepted remove or demote (the rejected senior of a mutual removal that shields the event) come last in the list, other restrictions before them, anything else first. The list is thinned out in the manner of delta debugging (try dropping half, then quarters, down to single events; a drop is kept only if the result still equals the full one). Citing the maximal events of what is left gives the tips.
5. **Bound.** At most 16 trial resolutions in all (the first trial counts). A trial resolves a parent-closed subset of the held events. If the bound is reached the best set found so far is used, and it is cited only if it is verified equal and has at most eight tips. More than eight, or no verified set, defers with the reason `no_equivalent_tips` (core `TipsError::NoEquivalentTips`, node `Deferral::NoEquivalentTips`). Nothing is written and no sequence number is used, as for every other deferral. A set that was not checked is never cited, so the search can only make a send wait, never make it wrong. The receiver is unchanged.

**Why events that are not locally valid are never cited.** Resolution gives only locally valid events to the attack evaluation. An event is locally valid only if all its parents are, and its validation reads only its own ancestors (`validate`, `validate_event` in `resolve.rs`); the order events are validated in is the smallest ready (class, id), and an invalid event releases no valid child, so the order of the valid events does not change when the invalid ones are removed. So dropping them, and everything below them, changes no verdict, member or role. This is proved from the code, and it also held in every fixture, 60 random logs and the junk-leaf tests (random logs alone missed the real divergence, so the proof is the reason, not the logs).

**Cost (release / debug, 4096 held events, one core).** One full resolution 163 ms / 2.2 s. Nothing to add (the common attack): one resolution of the accepted set, 163 ms / 2.2 s in total with the full one. A shield that must be cited with 4087 rejected junk leaves beside it: 13 trials, 500 ms / 6.6 s. The search failing at the bound (eight needed shields plus 4072 junk leaves): 501 ms / 6.7 s. The first trials are the large ones; the search halves quickly.

**What an attacker can and cannot do.** Events signed by a removed admin from the history before its removal are locally valid, are held (verdict `rejected`), and are handed to peers in catch-up like any held event (catch-up lists all held events; it does not filter by verdict). A removed admin is still a known node, so it can deliver them. Nine of them used to stop every send for good. Now they are ignored (test `rejected_and_invalid_leaves_are_held_and_forwarded_but_never_block_a_send`). Events that are not locally valid are held and handed on too and are ignored the same way.

**Residual: more than eight needed leaves can be built.** A rogue admin A forks *n* branches (each adds a member). Two honest admins remove A at the same time: B without having seen the forks, C having seen them. A then releases *n* late events "A removes B", one on each fork. Each is locally valid and rejected (C's removal attacks it), and each shields its fork from B's removal of A (round two), so leaving any one out changes the membership (core test `a_rogue_admin_can_make_more_than_eight_leaves_each_needed`). When an honest admin then makes any membership change, that change cites accepted events only and so cannot join the shields (a change that cited a rejected parent would itself be rejected). A cited set must then hold the honest change and all *n* shields: with *n* = 7 that is eight tips and the send works; with *n* = 8 it is nine tips and every send defers with `no_equivalent_tips` until storage pressure evicts one of them. The cost to the attacker is 2*n* signed events plus an honest concurrent removal of A by two admins (one of them not having seen the forks), which is an ordinary mutual-removal situation, not a break of any key. Before the honest change a smaller set (C's removal alone) is already equivalent here, but the search keeps every accepted open branch, so it does not find it; the honest change makes the question moot anyway. The search is also greedy within its bound: a case with a small equivalent set that it does not find in 16 trials defers.

**Options for the owner (not built; no limit or format changed).** (a) Let an admin's membership change cite a rejected shield as a parent. This is a resolution change and needs a decision. (b) Raise the eight-tip limit of a message, a format change. (c) Evict rejected leaves that no message needs, which loses the evidence the attack needs but also the evidence a receiver may want. (d) Accept the residual, since the attacker must own an admin seat and a second admin must act at the same moment.

### Step 3 wire format

The pinned-contact path adds these JSON discriminators. All fields are required. The outer box authenticates the pinned endpoints, and `Secure` also authenticates the inner payload in the personal ratchet.

| `kind` | Fields | Where it travels |
|---|---|---|
| `group_msg` | `id`, `group_id`, `wire` | Plain `Payload` or ratcheted `Inner` |
| `group_msg_receipt` | `group_id`, `message_id` | Plain `Payload` or ratcheted `Inner` |
| `group_msg_receipt_request` | `group_id`, `message_id` | Plain `Payload` or ratcheted `Inner` |
| `group_msg_capability` | `version`, `challenge`, `response` | Plain `Payload` inside the authenticated outer box |

`group_id` is 64 lowercase hex characters. `id` and `message_id` carry the same non-nil delivery UUID, stable across retries and re-encryption. Each new envelope has a separate UUID. The signed bytes in `wire` use canonical unpadded base64url and must decode as the group indicated by `group_id`. The signed kind byte selects the message or retract. Receipt lookup and confirmation must match the authenticated peer, group, pinned-contact path and delivery UUID. Unknown fields are refused. The membership, personal receipt, invitation and scoped-link discriminators retain their existing meanings.

Capability version 1 covers these three message and recovery types. A probe has a fresh non-nil UUID in `challenge` and sets `response` to false. A supporting contact echoes the challenge and version with `response` set to true. Only an authenticated reply matching an outstanding challenge from that exact pinned identity establishes support. Membership summaries are independent of this exchange. Unknown message support leaves the copy pending. The capability format is defined here for the live implementation.

The fixture signs a 512-byte message with four `seen` fingerprints and eight log tips, and a retract with the same header maxima. The signed items are 830 and 300 bytes on the wire respectively. Base64url gives the same encoded length for control characters as for ASCII text. The longest personal first flight uses an 82-byte header with a Hello ID. Established headers are 41 bytes. Each cell below gives outer ciphertext bytes followed by the worst-case envelope JSON bytes, measured by setting every ciphertext and nonce byte to 255. Frame and discovery bounds apply to that JSON.

| Payload | Plain | Personal first flight | Established |
|---|---:|---:|---:|
| Message | 1,527 / 6,462 | 2,123 / 8,846 | 2,068 / 8,626 |
| Retract | 820 / 3,634 | 1,181 / 5,078 | 1,126 / 4,858 |
| Receipt | 426 / 2,058 | 655 / 2,974 | 600 / 2,754 |
| Receipt query | 434 / 2,090 | 666 / 3,018 | 611 / 2,798 |
| Capability, largest accepted probe | 381 / 1,878 | | |

All originals fit the existing 32 KiB frame and 23,937-byte envelope budget inside a discovery hop. At the worst case, a plain full-size message wrapped in `Redelivery` takes 27,398 bytes of envelope JSON, above the discovery budget. Both secure forms of the full-size message can exceed the existing box plaintext bound when wrapped. The recovery path needs the D-23 original-packet retry when the wrapper cannot fit the selected path.

### Step 3a as built

Step 3a delivers messages and retracts between group members who are each other's pinned contacts. Group-only members, catch-up, the witness rule, mailbox deposit, app operations and Android are later steps. Every item below is in `crates/pathweft-node` unless it says `core`.

**Receipt slot.** The Step 2 message file still has no receipt slot, and step 3a adds no file for one. The delivery ID is derived: `delivery_id = UUID(SHA-256("pathweft/group-delivery/v1" || 0x00 || msg_id || recipient)[..16])` with the version-8 and variant bits set. The sender and the receiver compute the same ID, so the copy's `id` is checked on receipt (a mismatch is refused as malformed) and a receipt query is answered from the held store: the held message is the delivery evidence, and it survives a restart because Step 2 saves it before anything else. The receiver commits content (or the text-free stub) before it commits the ratchet or sends a receipt (GM-R13). What stays in memory only: which peers have answered a capability probe, the per-sender frame gate, the envelope log, and the times and envelope IDs of recent probe answers. A restart forgets them. A ratcheted copy whose exact ciphertext arrives again after a restart is not acknowledged at once; the sender asks (receipt query) or reseals under a fresh ratchet step, as in the recovery path below. This is an owner question (see the report).

**Group outbox.** One file per group, `<control>.group-outbox/<group>.json`, version 1, bound to the owner, with each record's signed bytes sealed at rest (AAD label `group_outbox`, group, `msg_id`). A record holds the item, its kind, the hop budget, the expiry (default one day, 1 s to 7 days), the snapshot of the other eligible members at send time and one delivery row per snapshotted member. A snapshot member is a pinned contact whose key is approved and who is a current member; a current member who is not a pinned contact was skipped in step 3a with the owner-visible reason `needs a scoped session (step 3b)` (step 3b serves such a member; see the next section), and a member whose replacement key is pending or rejected is skipped with `the member's key change is not approved`. A member added later gets no copy of an earlier item. The file keeps a watermark (`enqueued_through`) of the own sequence numbers it has queued: the send commits the item in the message file first and the outbox second, and a restart queues any own item above the watermark with a fresh snapshot. Limits (D-17): 16 records per group, 64 per node, 1 MiB per group outbox file; a full outbox first removes its oldest fully delivered records (see Making room) and otherwise refuses the send before a sequence number is spent, with an error that names `pathweft group outbox-forget`. Sends, retracts and the restart repair take one node-wide send lock, and the room for the record is reserved under it before anything is signed, so two concurrent sends at 15 of 16 records cannot both pass. A repair that finds an own item already queued leaves it alone, and queueing an existing record again with another hop budget or lifetime is refused. If the queueing fails after the message was saved, the repair runs again. No other limit or file format changed.

**Row states.** `queued`, `in_flight`, `unconfirmed`, `delivered`, `expired`, `cancelled`, `cancelled_removed`. Reasons: `capability_unknown`, `no_route`, `connect_failed`, `write_failed`, `receipt_timeout`, `not_eligible`, `key_not_approved`, `session_full`, `refused`. **One window rule.** At most eight packets per group are held at any time, on every path (first seal, recovery, reseal, re-encryption). A row takes a place in the window, and file room for its packet, before the ratchet step is spent, so a step is never used for a packet that cannot be saved. A row that has no place waits unsealed, is not scheduled (`next_due` ignores it, so the worker does not spin) and the worker is woken when a place frees (a receipt, a cancel, a forget, a release). The worker serves records and peers round-robin and reads the clock for each work item. A seal under a ratchet holds the contact's session lock until the row is saved, so a crash cannot lose the used step. The write is persisted as `in_flight` before bytes go out. A proven-unwritten failure gives up the packet and its place and the row returns to `queued` with a pause; it is sealed again later under a fresh ratchet step with the same delivery ID (a row that was written before goes back to `unconfirmed` instead). So eight unreachable peers cannot hold the window against a reachable one. A write that may have started waits ten seconds for a receipt, then becomes `unconfirmed`; the recovery path then asks once (receipt query, same delivery ID; later rounds ask plain), then redelivers up to twice (the personal `redelivery_packet` wrapper, or the original packet when the wrapper cannot fit: D-23), then releases the packet and its place, and reseals under a fresh ratchet step only when it gets a place. Every resend has a fresh envelope ID and the same delivery ID. **Reseal cap and the ratchet allowance.** A row is resealed at most ten times, after pauses of 5 s, 15 s, 45 s, 2 min, 5 min, 15 min, 45 min, 2 h, 6 h and 12 h (about 21 hours in all); after the tenth reseal it is exhausted and gets no more packets or work. A row therefore spends at most 12 ratchet steps in its life (one first seal, one ratcheted query, ten reseals). A peer has at most one row per record and the node holds at most 64 records, so at most 64 × 12 = 768 steps go to one silent peer, below the 950 sends since the last receive at which the session refuses (`SessionFull`) and below the 1,000 keys one message may skip. Group traffic alone cannot fill the session, and at least 182 steps stay for personal messages. A copy with a lifetime past the 21 hours is not resent live after that and has to arrive by catch-up (step 4) or the mailbox (step 5). A terminal state clears the packet. A removal, a key refusal or forgetting the group ends every live row for the member or group and writes nothing more (GM-R14). Cancel ends only rows never written. Forget removes a record only when no row is live.

**Routing.** A copy goes over the personal path with the existing hop rules (GM-R1): the router's local resume with the record's hop budget, discovery when no manual route exists, then a protected link or TCP. The packet's own `remaining_hops` is the record's budget. A copy to a blocked contact is allowed (see Blocking); every other send path still refuses a blocked destination.

**Capability (GM-R7).** Before sealing for a peer the node needs an authenticated response that echoes a live challenge sent to that exact pinned peer. It sends a probe at most once every twelve seconds, and a challenge lives sixty seconds. The probe interval is longer than the answer interval on purpose: a probe sent exactly ten seconds after the last would arrive just inside the receiver's window and go unanswered. A peer that never answers leaves the copy `queued` with reason `capability_unknown`, unsealed and cancellable. A probe is answered at most once every ten seconds per peer. A blocked contact's probe is answered only while a group joins the two of us (D-42); with no shared group it is ignored and counted as `probe_blocked_no_group`, so the answer cannot tell a blocked contact that this node is up.

**Receive order.** Plain `group_msg` from a peer already known to speak the ratchet is refused (downgrade). Then: the group must be held and the sender a pinned contact; each plain envelope ID is looked at once before the gate, but only after the group is held and the sender is a pinned contact, so junk for an unknown group cannot push real entries out of the log: the frame gate (128 frames per sender and group per hour; 20 malformed frames per hour pause the sender for the rest of the hour) is charged once per envelope, an envelope is handled at most 3 times in total (the first sighting plus two repeats: the original-packet retries of D-23, whose first answer may have been lost, as many as the sender's `REDELIVERIES_BEFORE_RELEASE`) and further repeats are dropped with no charge, from a log of the last 4,096 envelope IDs (the log holds receipt-query envelopes as well as copies), so replayed captures cannot use up the real sender's hour. The log is keyed by the envelope ID together with the sender, the group and the kind of frame (copy or receipt query), so a free repeat must be the same kind of frame from the same sender in the same group as the first sighting. Any other use of the ID is its own frame, charged and recorded under its own key, so a contact that uses someone's captured ID first cannot take that sender's place. The log is only read until the gate has decided and an entry is written only when the gate says yes: a frame the gate refused (over the hourly limit or paused) takes no entry and no place in the eviction queue, so refused junk cannot push real entries out, and sending it again is a fresh frame, charged and limited again. An entry that expired and is admitted again takes a new place at the back of the log. A capability probe has its own small guard and never enters this log (so it gives a later copy or query no free repeat and cannot evict their entries): an answered probe's envelope ID is remembered per peer, only after the probe passed the answer slot, and a repeated probe envelope is dropped (`replayed`) and takes no answer slot. The probe guard holds at most 360 IDs per peer (an hour of answers at one per ten seconds, derived from the answer interval) and expires them after an hour; the gate is applied before any membership lookup; the wire decodes; the signed author (read from the verified item, never defaulted to the sender) equals the direct sender, otherwise the copy is refused as `not_the_author` and gets no receipt, so a member cannot relay another member's item; the copy's `id` equals the derived delivery ID; the author is a current member at this node's view (otherwise the copy is refused as `needs_witness` and no receipt is sent) and the key is approved; the Step 2 intake runs; the app-visible event `group_message_received` is raised only if the author is not blocked at that moment; the ratchet is committed; the receipt goes out (ratcheted when the copy was ratcheted). A receipt query is answered only for a current member whose key is approved, and a query is answered at most as often as the frame gate allows.

**Blocking (D-42, GM-Q2).** The typed exception is narrow. From a blocked pinned contact the node accepts only: group-message copies (stored as the text-free stub), their receipts, receipt queries and the capability exchange, plain or inside a ratcheted packet or a redelivery wrapper. A valid copy gets a transport receipt. Ordinary text, membership work, personal receipts, session acks, restarts and resets from a blocked contact stay dropped with no state change: a blocked contact's duplicate, deferred, restart, undecryptable or filtered ratcheted packet is dropped without a reset. A strict restart request from a blocked contact saves nothing (the block is passed into the session receive, so no restart request is stored). A first flight or restart from a blocked contact that carries a group-message payload is accepted only while the owner and that contact share a group (the rule for a probe); otherwise it is dropped with no state change, strict or not (D-45a). Mailbox pickup refuses group message traffic, from a blocked contact as a blocked drop and from any other as `non_direct`. The blocker's own copies still go to the blocked contact. A discovered path to a blocked contact is not available (blocking removes the contact from discovery), so those copies use manual routes and links.

**Re-encryption.** When a session is lost and replaced, the personal re-encryption pass also reseals the live group copy rows of that contact under the new session with a fresh envelope ID and the same delivery ID. A failure there is reported as a `reencrypt_error` event with `scope` `group_messages` and is tried again on the next pass; it is not swallowed.

**Send commit.** Under the send lock a send first checks that the group is known and the owner a current member (a send that will be refused prunes nothing and marks nothing), then repairs: every own item the message store holds above the outbox mark is queued before the new item is signed, so a later record never moves the mark past an item an earlier send saved but could not queue (an enqueue failure, a send cut off after its save). The repair runs before anything is pruned. It asks for room before it queues each item; when the outbox is full it removes the oldest fully delivered records, one at a time, as a send would, and when none can go the send is refused with the error that names `pathweft group outbox-forget` (never "try again in a moment"). A repair that fails for any other reason refuses the send with "try again in a moment" and has removed no record. Only after the repair does the send make room for its own record. The group is marked not reconciled from the repair until the new item is queued, so the folder scan repairs a cut-off send too, and it is marked reconciled again only when the repair really ran (not for an unknown group or a send by a non-member). If the repair cannot finish, the send is refused before anything is signed.

**Making room (D-44).** When a send or retract needs room in a group outbox (16 records per group, 64 per node, or the file size), the node removes the oldest record whose member rows are all `delivered` (a record with no recipients counts), again and again until there is room: within the group for the group and file limits, anywhere on the node for the node limit. A record with any row that is `expired`, `cancelled`, `cancelled_removed`, `unconfirmed` or still live is never removed automatically; only `outbox-forget` removes it. The removal and the new record's room are settled under the send lock before anything is signed, so a crash cannot leave a signed message without its record, and the watermark `enqueued_through` is unchanged, so a removed record is not queued again. Each removal raises the event `group_outbox_pruned` and adds one to `group_messages.pruned` in the status. When nothing can be removed the send is refused and the error names `pathweft group outbox-forget`.

**Re-join numbering (D-43).** Forgetting a group saves one note, the last own message number used in it, in the private group-state file before any group file is removed, so a forget that fails and is asked again still has it (a larger number replaces a smaller one and a smaller never lowers it) (`<control>.groupstate.json`, field `message_notes`, newest last, at most 256, the oldest dropped, one per group). The file version stays 2. Older files have no notes and are read as before. A re-joined group starts numbering above its note. Members' reports of the highest number they hold come in step 4.

**Owner operations.** `group_message_send`, `group_message_retract`, `group_messages` (paged), `group_message_outbox` (paged), `group_message_cancel`, `group_message_forget` over the control socket; the commands are in `docs/groups-node.md`. Status gains `group_messages` (counters, refusals by reason, rows by state, `pruned`). A public relay refuses all of them, the outbox, cancel and forget requests included. A group forget whose message store cannot be read still goes ahead, but the answer carries `message_number_note_skipped: true` and the node raises `group_message_number_note_skipped`: the D-43 note of the last message number was not kept.

**Worker and storage.** The worker runs as one of the node's background jobs; `shutdown` stops it and it holds neither the node state nor its lock afterwards. A change of the outbox saves a whole file (up to 1 MiB, with an fsync), so it runs where blocking is allowed on a multi-threaded runtime, and the folder of message stores is scanned on a blocking thread at most every ten seconds. Events are raised only after the outbox lock is released.

**Tests.** Two-node and three-node local runs (plain and ratcheted): delivery both ways, restart mid-send, an offline member that catches up, a peer that never answers the probe, retract, lost receipt recovered by one query with no resend, removal stopping a queued copy, the 24-recipient snapshot with a later newcomer left out, the 16-record limit, the blocked-contact exception both ways (plain and ratcheted), the witness refusal, the frame gate before membership (with the author already removed), the downgrade refusal of a plain copy after a ratcheted session, a lost receipt plus a lost answer ending in a redelivery held once, a forgotten record not re-queued after a restart, the skip reasons for a member who is not a pinned contact and for a replacement key that is rejected, and blocked-contact copies when the block is set before any session exists, a receipt query from a blocked contact, and replayed ciphertext. Review fixes (7 December): eight unreachable members and one reachable one (the reachable one is delivered at once), more than eight unconfirmed rows never holding more than eight packets, concurrent sends at 15 of 16 records, an enqueue that fails after the save and is repaired, the author check (relayed item, wrong delivery ID, unapproved key, paused sender), a strict restart from a blocked contact saving nothing, replayed plain copies and queries not locking the real sender out while a same-envelope retry is still answered, the blocked-contact gates both ways (personal receipts, membership summaries, session acks and ratcheted receipts stay dropped; mailbox pickup of group traffic is dropped as blocked or as `non_direct`; copies, receipts and queries still cross), re-encryption of a sealed copy after the receiver lost the session, a probe from a blocked contact answered only with a shared group, a public relay refusing the outbox requests, the removal of delivered records to make room (node level, and the unit cases: oldest first, never a record with a failed or unconfirmed row, records without recipients, the node limit across groups and the group limit within one), a forget with an unreadable store, and the worker releasing the node lock at shutdown. Unit tests cover the outbox store (window of eight, round robin, receipt exactness, recovery, expiry, removal, cancel and forget, limits, tampered and sealed-at-rest files) and the re-join notes.

**Ratchet budget (D-45c).** One row costs at most 12 ratchet steps in its life: a first seal, one ratcheted receipt query, and ten reseals; a seal that fails after its step was spent because the packet could not be saved (an I/O error on the outbox file) counts as a reseal and pauses the row on the same slow schedule, in memory too if the file cannot be saved. At most 64 records are live, so the bound is 64 x 12 = 768 steps, under the 950 sends the session allows. Known limit: this bound covers the live records only; cancelling or forgetting a record and then sending again adds new rows, so more steps can be spent over time. `SessionFull` (950 sends since the peer last wrote back) still protects the skip limit, and refuses a send with nothing changed.

**Known limits.** A seal that fails after its ratchet step was spent (the packet could not be saved) is counted as a reseal and paused (`seal_failed`); the count is kept in memory even when the file cannot be saved, but a restart before a successful save forgets it, so after each such restart the row may spend one more ratchet step than the 12-step bound counts (one per restart, and only while the disk keeps failing; the session's own limit of 950 sends still protects the peer). Capability support, the frame gate, the envelope log, the probe guard and probe-answer times are memory only; a restart forgets them, and a sender restarted within ten seconds of a probe waits one more probe interval for the answer. The outbox watermark is not seeded from the D-43 note, so an outbox file lost while its store survives can queue old items again (carried to step 4). A row is chased live for about 21 hours (the reseal cap). The outbox listing is paged (four records a page). A restart's reconcile queues an own item with a fresh snapshot and the default lifetime. A full-size message that needs the redelivery wrapper falls back to the original packet on paths that cannot carry it (same envelope ID, so a relay that has seen it may drop it). A real probe dropped because the 10 s answer slot was taken is not recorded in the probe guard, so a captured copy of it can take one answer slot later; this is bounded (one slot per ten seconds per peer) and harmless, because the peer retries its probe. Group-only members are served from step 3b (next section). No catch-up, witness rule, mailbox deposit, app operations or Android yet.

### Step 3b as built (8 December 2026)

Step 3b delivers messages and retracts to **group-only members**: current members who are not pinned contacts. Step 3a (the pinned-contact path) is unchanged in behaviour. Catch-up, the witness rule, mailbox deposit, app operations and Android are later steps. Items are in `crates/pathweft-node` unless they say `core`.

**One path, no exceptions (D-32, D-42, GM-Q1).** A copy, a retract, a receipt or a receipt query for a group-only member is written only as a scoped ratchet `Secure` packet, directly to the member over the Protected Link this node holds to its owner route, through `scoped_transmit` (it offers the capability proof first and sets the hop budget to zero whatever the record's budget). It never uses the router, discovery, a transit relay, a mailbox, generic app text, the personal `Redelivery` wrapper, or a plain or sealed scoped bootstrap packet. With forward secrecy off there is no scoped ratchet, so such a member is skipped when the send is queued, with the owner-visible reason `needs forward secrecy (scoped ratchet)`; with Protected Links off the reason is `needs Protected Links (group-only exchange)`. A row queued by an earlier run that now lacks either switch waits with `scoped_unavailable` and is kept.

**Blocking has no exception here.** The D-42 / D-45(a) exemption is for pinned contacts only. Blocking a group-only member removes its route, proofs and scoped session (D-24); its live rows end (`cancelled_removed`, reason `blocked`), a later send gives it a row that ends at once without sealing anything, and nothing it sends on the scope is accepted. Removal from the group, a refused key and forgetting the group end the rows the same way (`not_eligible`, `key_not_approved`).

**Support signal (GM-R7), as built.** (This is a deliberate exception to the rule that a plain scoped packet after a ratchet session exists is dropped as `group_plain_after_secure`: kind 8 is handled before that rule, so the signal works once a session exists. It is the only plain scoped kind admitted that way, and it carries no group data.) Before sealing for a group-only member this node needs an authenticated answer to its own live challenge, as on the contact path. The probe and the answer are a **plain signed scoped packet of a new kind, `message_capability` (kind 8)**, on the proven link. They are not in the ratchet, because a probe in the ratchet costs a step each time: with a 12-second probe interval an old peer that never answers would use up the session's 950 sends in about three hours and starve the membership traffic that shares the scope. The signal carries only the version, a challenge and a flag; it carries no message content and spends no ratchet step. Pacing is the contact path's: one probe at most every twelve seconds per peer, a challenge lives sixty seconds, a probe is answered at most once every ten seconds per peer and once per envelope, and a node that cannot take a scoped copy (no ratchet) does not answer. **Old peers:** a build from before step 3b does not know kind 8, fails to open the packet, counts it as rejected and changes nothing (no reset, no pause of that sender's membership traffic); the row stays `queued` with reason `capability_unknown`, nothing is sealed, and it can be cancelled. If a copy reaches such a peer anyway (a stale answer), its strict inner allowlist refuses the inner type before any commit, so there is no ratchet advance, no reset, no acknowledgement and no receipt; the row stays unconfirmed. Both are tests (`an_old_peer_refuses_the_signal_and_the_copy_without_a_reset_or_a_pause`, `an_old_peer_that_is_sent_a_copy_anyway_commits_nothing_and_asks_for_no_reset`).

**Core.** `ScopedGroup::verify_inner` now also admits the three message inner types (`GroupMsg`, `GroupMsgReceipt`, `GroupMsgReceiptRequest`) and only for the wrapper's own group; everything else is refused as before. A message copy is parsed there but not judged: its signed item is checked at intake, where a malformed copy is charged to its sender, as on the contact path. The new scoped kind carries only a capability payload, and the message family is refused in every kind but `Secure`.

**Receive order (GM-R13), group-only.** Authentication of the sender as a group member; the proven direct link and the owner route for this group and peer; ratchet decryption with the `verify_inner` allowlist as a filter (a refused inner commits nothing and starts no reset; a replayed ciphertext is stopped here by the ratchet's own duplicate check); then, **before the ratchet commit**, the same intake as the contact path: the frame gate shared with 3a (keyed by peer and group; the scoped packet's envelope ID goes to the shared envelope log with the 3a key shape (envelope, sender, group, kind), so an exact retransmission of a packet whose receive was interrupted is charged once and handled at most three times in all: D-45), wire decode, signed author equals the direct sender, delivery ID, author a current member with an approved key, Step 2 intake. Only then is the ratchet commit made, and the receipt is minted under the same scope lock on the record the copy arrived on, then written after the lock is dropped. A copy refused for a reason that is not an error (not the author, `needs_witness`, rate limit, a malformed item) commits with **no receipt**, so the sender is not left holding a message key it can never use; an intake that fails with an error commits nothing. Authorization, the route and the proof are rechecked after decryption, and once more after the intake and before the commit and the receipt.

**Sender rows.** The snapshot includes group-only members whose key is approved when Protected Links and forward secrecy are on. The path is chosen per work item (see Path change). Waiting reasons, each shown in the listing: `no_route`, `no_proof` (the member has not proved the group on a live link to this node: proofs are memory only), `no_hello` (no Hello of the member's yet, or its scope was evicted: D-34), `capability_unknown`, `session_store_full` (the scope store is at its limit), `restart_pending` (a restart of the scope needs the owner's approval), `scoped_unavailable`. Authorization, the route, the proof and the pending restart are rechecked at seal time (under the scope lock), before the write, and at each retry. Clearing a route stops traffic and **keeps the row queued**; a route set, a proof accepted, a Hello recorded, a reset applied and a restart decision wake the waiting rows of that member at once. The window of 8 packets per group is shared with the contact path: a place and file room are reserved before the ratchet step (`reserve_seal`). A receipt confirms a row only on the path the row was sealed on. A scoped reset or a D-34 eviction of the sender's scope leaves a sealed packet whose ratchet key is no longer among the scope's live sending keys: that is detected at the next work item, the packet is given up and the row is sealed again, with a **fresh envelope ID and the same delivery ID**, counted as one reseal.

**Path change.** The path is re-evaluated at every work item, and recorded on the row when a copy is sealed (`path`: `contact` or `group_only`, shown in the outbox listing; for a row with no sealed copy the listing shows the path it would take now). If a member becomes or stops being a pinned contact while a copy is sealed, the copy sealed for the other path is given back (counted as one reseal, same delivery ID) and sealed on the path that is eligible now. A receipt of the other path confirms nothing, so a row is never delivered by a receipt that arrived by a path it was not sent on.

**Ratchet bound for a scoped session.** One row costs at most 12 steps of the scope's session in its life: a first seal, one ratcheted receipt query (only in the first round, before any reseal) and ten reseals (orphan reseals and path-change reseals count as reseals). The original-packet retries (D-23) cost no step. At most 16 records are live per group, so the live records of one group cost at most 16 x 12 = 192 steps on one (peer, group) scope **at one time**. This bounds the live records only: a record that is replaced (delivered and removed to make room, cancelled or forgotten) lets new rows spend more steps over time, the same known limit as 3a. The support signal costs none. Membership traffic and acknowledgements share the scope's 950 sends since the last receive; their share is outside this bound, as it was before step 3b. The store's own limit (`SessionFull`, 950 sends since the peer last wrote back) is what protects the scope, and it refuses a send with nothing changed.

**Owner commands and status.** `pathweft group outbox` shows each member's `path`, `reseals`, and for a waiting or ended row the `reason` and its words (`detail`). Status `group_messages` gains `live_rows_by_path` and a `group_only` object: sealed, written, received, receipts sent and confirmed, queries answered, resealed, and refusals by reason. The refusal reasons are the 3a reasons, counted for the scoped path apart.

**Persisted format.** The outbox file stays at version 1. A delivery row gets one new field, `path`, with a serde default: it is left out for a contact row, so a contact-only file is byte for byte what 3a wrote, and a 3a file reads with every row on the contact path. The skip list gains two reasons (`needs_forward_secrecy`, `needs_protected_links`); the 3a reason `needs_scoped_session` still reads and is shown as "needed a scoped session (queued before group-only delivery existed)". **Flag for the owner:** the file is not readable by a build from before step 3b once it holds a group-only row or one of the new skip reasons (the old reader refuses unknown fields and reasons). Rolling back to a 3a build after using 3b needs `outbox-forget` of those records first.

**Known limits.** A proof is memory only, so after a restart a group-only row waits with `no_proof` until the member dials in again; from `no_proof` this node asks the group network to dial the member's route again at most every ten seconds per pair (no message ratchet step is spent), so a sender restarted while its dial failed finds its way back without the peer restarting. A scope evicted on the sender (D-34) leaves the row waiting with `no_hello` until a new Hello exchange. Capability answers, the frame gate and the envelope log are memory only (as in 3a). A group-only copy is sent only over a link this node holds; there is no relay, mailbox or later-delivery path for it, so a member that never comes online leaves the row live until it expires (one day by default) or is cancelled. A copy refused for a reason other than an error is not retried by the sender (it has no receipt and is chased by queries, then redelivery, then reseals, up to the same cap as 3a). Not covered by a node-level test: the `session_store_full` and `restart_pending` waiting reasons. A malformed copy is charged to the sender's frame gate on the scoped path too: 20 in an hour pause that sender's group message copies and receipt queries in that group for the hour (the same rule as the contact path); the gate does not touch membership traffic. Catch-up, the witness rule, mailbox deposit, app operations and Android are not in this step.

**Tests.** `node::tests::group_messages_scoped` (32 multi-node tests: 17 from the first round, 11 from the review fixes and 4 from the re-check fixes below, plus an outbox unit test): delivery and retract both ways, a mixed group (contact and group-only), a lost receipt recovered by one query, route clear then re-add, a sender restart, reseal after a scoped reset and after a D-34 eviction, forward secrecy off, a block, a removal, a plain copy from a non-contact refused on the personal path, a ratcheted copy for the wrong group, a replayed scoped copy, a relayed copy (not the author), both old-peer cases, and the window of 8 across both paths; plus outbox unit tests (path-exact confirm, `reseal_now`, `poke`, an old file) and core unit tests for `verify_inner` and the new kind. Measured sizes are in the table below.

| Packet (group-only, inside the ratchet) | signed item | inner | Secure body | box ciphertext | worst envelope JSON |
|---|---|---|---|---|---|
| message, first flight | 830 | 1259 | 1855 | 2989 | 12310 |
| message, established | 830 | 1259 | 1800 | 2915 | 12014 |
| retract, first flight | 300 | 552 | 913 | 1733 | 7286 |
| retract, established | 300 | 552 | 858 | 1659 | 6990 |
| receipt, first flight | 0 | 158 | 387 | 1031 | 4478 |
| receipt, established | 0 | 158 | 332 | 958 | 4186 |
| receipt query, first flight | 0 | 166 | 398 | 1046 | 4538 |
| receipt query, established | 0 | 166 | 343 | 973 | 4246 |

All fit the 32 KiB frame (32768) and the 23,937-byte discovery budget; the largest is 12,310 bytes. The per-packet room the outbox keeps free in its file for each place in the window (`PACKET_RESERVE`, an internal sizing constant, not a limit) was raised from 10 KiB to 13 KiB so that it covers the largest scoped packet (12,310 bytes; the contact path's largest is 8,846). The limits themselves are unchanged: 1 MiB per group file, 16 records per group, 64 per node, a window of 8. The effect is that a nearly full file refuses a new record 24 KiB (8 x 3 KiB) earlier than before. This is flagged for the owner in the report.

#### Step 3b review fixes (8 December 2026)

**Decisions recorded.** The owner decided (D-46, 8 December): a kind 8 `message_capability` signal outside the ratchet session is allowed (the exception above stands), and the outbox file stays at version 1 with the optional `path` field. The coordinator accepted: the 13 KiB `PACKET_RESERVE`, a blocked member's row ending as `blocked`, and malformed copies charged to the frame gate. No limit, file version or security rule changed in the fix round.

1. **Capability support is per scope.** The group-only path keeps its own challenge and support table keyed by `(group, peer)`, apart from the contact path's table (bounded at `MAX_CONTACTS * 4` pairs; the single-use challenge, its 60-second life and the probe pacing are unchanged). An answer counts only for the group and path of its challenge, so an answer given in a second group does not open the first, and support learned while the peer was a pinned contact does not survive its unpinning. The scoped entry is cleared when the scope ends (route cleared, block, removal, key change, forget) and when a pinned contact path takes over; the sweep drops entries whose pair is no longer an authorized, routed group-only scope.
2. **A sealed copy that loses its prerequisites gives its place back.** When the route, the proof or the support is gone (or the member is blocked, removed, or not eligible for the path), the sealed group-only packet is released: it no longer holds a place in the window of 8. The delivery ID, the written state (a row that was written returns to `unconfirmed`, an unwritten one to `queued`) and the reseal accounting are kept (the release counts as one reseal), and no ratchet step is spent. A contact copy in the same group is then delivered promptly instead of waiting behind eight scoped rows that cannot be sent.
3. **The intake is checked inside the storage transaction.** For a group-only copy the authorization, the owner route, the live proven link and the not-blocked condition are checked in the same slot as the group's lock (`message_intake_scoped`), after the lock is taken, and the copy is saved only if they still hold. A revocation made before that check (the block list saved, the route removed) leaves the store untouched; one made after it finds a copy that arrived first (see Revocation (as built) below). The group-only path never takes the blocked-contact stub branch of the contact intake. The recheck before the ratchet commit stays.
4. **The one receipt query of a round is persisted before its ratchet step.** The query attempt is saved first; only then is the query minted and sent. A failed save or a crash cannot let the next pass mint another, and an interrupted round falls through to the redelivery of the original packet and then the reseal. The contact path had the same order and is fixed the same way.
5. **Restart recovery has a retry from `no_proof`.** From `no_proof` the sender dials the owner's route again (the proof goes on the link), at most once per ten seconds per pair, with no message ratchet step (the re-check below made this a proof-only dial; the first version went through the membership announcement). **Not proven:** a permanent stall with a running peer could not be reproduced. In the experiments (both routes wrong while the sender restarts, then restored with both nodes running) the row was delivered with and without the retry; the other recovery triggers (a Hello, a proof, a route set) already bring the proof back in that case. The test checks that the retry is scheduled, that its announcement is dialled again and again while the proof is missing, and that the copy is delivered once the peer is back. The retry cannot help when the member has no working route back to this node: the member must dial too, because a proof is the member's own proof on a link. A failed retry dial also starts the ten-second announcement pacing, so a recovery that would have come at once after the route returned can wait for the end of that interval (measured: about 1 s without the retry, about 10 s with it). Flagged for the coordinator.
6. **An interrupted receive is charged once.** See the receive order above.

**Tests added (11).** `scoped_support_is_per_group_apart_from_the_contact_path_and_bounded`, `support_learned_as_a_contact_does_not_open_the_group_only_path`, `clearing_the_route_forgets_what_was_learned_about_the_member`, `eight_sealed_group_only_copies_do_not_starve_a_contact_when_their_routes_go`, `a_route_cleared_while_the_intake_waits_leaves_nothing_saved`, `a_block_during_the_intake_saves_no_stub_for_a_group_only_member`, `a_failed_save_cannot_let_the_scoped_receipt_query_spend_a_step_twice`, `a_failed_save_cannot_let_the_contact_receipt_query_spend_a_step_twice`, `a_restart_during_a_failed_dial_still_ends_with_a_proof_and_a_delivery`, `a_retransmission_after_an_interrupted_receive_is_charged_once`, and `a_member_pinned_and_unpinned_mid_send_changes_path_and_is_delivered_once` (the path change, node level, group-only -> contact -> group-only). The mutation results are in the report (`review_fixes_8_dec`).

#### Step 3b re-check fixes (8 December 2026)

An independent re-check confirmed fixes 1, 4 and 6 above and found three things left.

1. **A closed link is no proof.** Delivery eligibility (`scoped_proven`) now reads the proofs held by the live links, with the member's current key, not the remembered `proved` pair (which outlives its link and is kept for the D-33 removal notices). When a link is dropped, the pairs it had proven are noted and the group message worker is woken; it gives back the sealed copies of every pair with no live proof left (their places in the window, no ratchet step, one reseal each, paced as in item 4), and the rows wait with `no_proof`.
2. **The `no_proof` retry is a proof-only dial.** It dials the owner's route and puts this node's capability proof on the link, and sends nothing else: no summary, no ratchet traffic. The earlier retry went through the membership announcement and sent `GroupHave` over an active scoped ratchet, so a member that was dialled but never proved back cost a step on every repeat. The retry is paced at one dial per ten seconds per pair; the membership announcement pacing is separate and unchanged. A member must still prove itself (by dialling this node), so the retry only helps where the member can reach this node.
3. **Give-back replacement seals are paced.** A sealed copy given back because its route, proof or support went away frees its window place at once, but the replacement is sealed on the reseal schedule (5 s, 15 s, 45 s, ...), and a wake-up (a route set, a proof) does not cut that pause short. A path change or a lost session still reseals at once. Several quick clear-and-restore cycles therefore cost at most the first one or two reseals instead of all ten. No persisted field was added: the pause uses the row's existing last attempt time.

Also: a pinned-contact receipt recovery test (`a_lost_scoped_receipt_is_recovered_by_one_ratcheted_query`) now allows one redelivery of the same packet (it asserts one query, delivered, no reseal), as step 3a does; a redelivery can go out under load before the answer is applied. After a block or a removal, the scoped support of the member is asserted forgotten.

**Tests (re-check).** `a_closed_link_is_no_proof_and_the_sealed_copy_gives_its_place_back`, `the_proof_retry_spends_no_ratchet_step_when_nobody_proves_back`, `quick_route_clear_and_restore_cycles_do_not_exhaust_the_row`, the outbox unit test `give_back_paces_the_replacement_seal_and_a_poke_does_not_cut_the_pause`, the rewritten `a_restart_during_a_failed_dial_still_ends_with_a_proof_and_a_delivery` (counts proof-only dials), and `supports_scoped` assertions in the block and removal tests. Mutation results are in the report (`recheck_fixes_8_dec`).

#### Step 3b final fixes (8 December 2026)

A last re-check confirmed the proof-only retry and found three more things (and a test assumption, item 4).

1. **An ordinary backoff never shortens a reseal pause.** `wait` (a row that cannot be sealed or written says why and backs off) takes the later of its backoff and the deadline the row already has, so a row given back in the same worker pass keeps its pause of the reseal schedule instead of retrying after one second.
2. **A proof lost during the receipt wait gives the place back.** A copy that was written successfully stays "in flight" for the ten-second receipt wait. The row now knows whether a write is actually running (`writing`, in memory only: it is set when the write starts and cleared when it ends). When the proof of a pair goes, a written copy that waits for its receipt is given back like any sealed one: packet and place freed, delivery ID and written state kept, back to `unconfirmed` (not `queued`), paced on the reseal schedule. A write that is running is never touched. The outbox file stays at version 1; the flag is `#[serde(skip)]`, so nothing is saved and no old file changes.
3. **A queued dial cannot connect after a revocation.** `scoped_link` passes the link pool a check (the member's key and the route as they were when it started). The pool asks it again after the wait for its dial lock, with nothing opened yet and right before the TCP connect; if it fails, no connection is made. An open link is returned as before. The test covers a route clear; a block or a removal ends the same authorization test inside the check but has no test of its own.

Also: the redelivery assertion of `a_lost_scoped_receipt_is_recovered_by_one_ratcheted_query` now counts redeliveries where they are sent (the `redelivery_sent` event), because the row's own counter is raised only after the write and only while the row is still unconfirmed, so a redelivery that races the confirming receipt is missing from it (the events of the contact path are told apart by `path` and `recipient`).

4. **The `the_proof_retry_spends_no_ratchet_step_when_nobody_proves_back` failures were a test assumption, not a bug in the retry.** The test failed often on office-linux with the ratchet send position 8 steps past what it expected (14 against 6). Every ratchet encryption of one failing run was traced (a temporary trace in `encrypt_on_locked`, removed): none came from the proof-only dial. The steps were the group control events of B's own outbox (`process_outbox` -> `process_scoped_entry`): one `group_events` entry for C was asked about again, each round a ratcheted `receipt_request` plus the packet again (two steps), six rounds in the traced run, plus one `group_have` from the startup announcement. A traced passing run showed that the entries are queued while the test sets itself up (`scoped_ready`: one by C and one by B, each answering the other's summary, in `answer_group`), not after the restart. So the likeliest cause of the intermittency is whether B's entry for C has been receipted by the time the test clears C's route and stops B: if it has, nothing is waiting after the restart (eight traced passing runs: nothing for `cancel_scope` to cancel); if not, B's outbox goes on asking after the restart while C has no route back. That was not traced in a failing run. The test therefore cannot compare the position over time. It now holds the peer's session lock, under which every ratchet step is taken, for the whole measurement: nothing else can take a step, and a retry that needed one (an announcement, a query) would block on the lock and never finish. The startup exchange is waited out first (its later rounds are held off), then the retry must run twice with the lock held and leave a live link to the route open. All waits are bounded; its only failure is the 40 s timeout, which means something needed the ratchet lock or blocked the exchange job loop. It fails when the retry is made to announce (the dial then blocks on the lock).

   **Flag for the coordinator, not changed here:** the outbox recovery of a group-only entry that is never receipted has no cap. `redelivery_attempt` only backs off (`schedule_recovery`, at most 30 s), and `enqueue_scoped_group` gives the entry the full lifetime (`MAX_TTL_MS`, 24 hours), so a member that never receipts costs two ratchet steps per round, about 240 steps an hour once the backoff has reached its cap, which reaches the scope's limit of 950 in roughly four hours. This is the group control path of E-7 2c, not step 3b; the group message path is bounded (one query, two redeliveries, then the copy is given back). A bound like the latter is worth deciding on.

**Tests (final).** the outbox unit tests `an_ordinary_backoff_never_shortens_the_pause_of_a_given_back_row`, `a_written_copy_in_its_receipt_wait_is_given_back_but_a_running_write_is_not` and `eight_written_copies_in_their_receipt_wait_give_the_window_to_another_member` (the freed places go to a ninth member; a node-level version with eight copies in flight at once was not possible, because the worker seals the copies one after the other and the first leave their receipt wait before the last is written), `a_proof_lost_during_the_receipt_wait_gives_the_place_back_as_unconfirmed`, `a_dial_queued_behind_the_pool_lock_does_not_connect_after_the_route_is_cleared`. Mutation results are in the report (`final_fixes_8_dec`).
#### Revocation (as built)

A revocation (a block, a route clear, a removal, a key refusal) changes its durable state first and cleans up second, and the group-only intake asks the changed state under the group's lock.

- **Order.** `contact_block` saves the block list, cancels the contact's waiting messages, closes its invitation stages and runs `sweep_scopes`; `group route clear` removes the route (the file) and then forgets the scoped support entry and gives the sealed copies' window places back. If a cleanup step fails, the invitation stages, the sweep and the mailbox-label removal queueing still run, and the first cleanup error is returned after them; every such error says the block itself was saved, and the block stays in force. The sweep also ends the live group-message rows of a member whose scope ended (`blocked`, `not_eligible`, `key_not_approved`) and drops the scoped support entries without a route. Its list of scoped peers includes every peer whose scoped session lock is held, and a peer whose scope save failed ambiguously stays visible until a successful save or sweep checks it, so a first scoped session whose save is still under way is waited for and removed by the same sweep. Every step is its own change and is repeated on the 60 s tick and at start, so a restart finishes what a stop interrupted: the block list and the routes file are already saved, and the startup sweep removes the sessions of a pair that is no longer authorized.
- **The intake.** A group-only copy is checked after the group's lock is held and saved under the same lock (`message_intake_scoped`): the authorization, the owner route and the live proven link are asked again there, so a revocation that was saved before the check leaves the store untouched and the group-only path never takes the blocked-contact stub branch. The ratchet recheck before the commit stays.
- **A block returns when its cleanup is done.** There is no bounded wait, no deferred cleanup, no pending state and no refused unblock. A command may wait for one save that is already in progress (a scoped receive keeps the peer's session lock while it saves, so the block's session cleanup waits for it, including the first save of a scope).
- **Known limits.** (1) A copy that passed the in-lock check before the block simply arrived first: it is saved, and the block follows. (2) A block can wait for one save in progress, as above; an owner command is not hard-bounded. (3) The sweep waits, while holding `removal_sweep`, for every peer with a scoped guard in progress, including already-authorised ones; a long-held guard can therefore delay the block and the 60 s tick. A possible later fix is to track the group as well as the peer and skip peers whose scopes are all authorised. (4) The intake predicate reads the route, then the live proof, without holding the route mutex across both; an intake already inside the predicate when `group route clear` returns can still pass (a narrower form of limit 1, theoretical, from the focused review of 9 December). (5) `contact_block` can report success while `sweep_scopes` failed to remove a route or a session: sweep errors are logged, not returned (pre-existing behaviour). A possible later fix is to return the first sweep error after all cleanup. (6) If queuing the mailbox label removal fails after its rename, the removal is on disk but not in the worker's memory until restart (`mailbox/client.rs`, `ClientStore::write` updates memory only after the write succeeds; pre-existing behaviour).

### Step 4 design (14 December 2026)

This addendum specifies the MVP catch-up path. A returning member pulls eligible, retained items from whichever eligible member it can reach, even when the author is away or live delivery has stopped. A supplier needs to hold the item or its retract proof. Missing evidence is reported as a gap. D-47 question 3 sets the mailbox boundary, D-45 ends the live message chase after about 21 hours, and D-48 ends the scoped **membership** chase on the same schedule. Missed membership events still use the existing membership exchange. See [MVP done-check 5](mvp.md#how-we-know-it-is-done) and [D-41 through D-49](../PROJECT_PLAN.md#accepted-decisions).

#### 4.1. Endpoint authorization and encoding

Use the contact path for a pinned peer and the scoped path for a group-only peer. On contacts, send directly using the approved key and existing personal envelope rules. With an applicable personal ratchet, seal the typed inner form and obey the existing plaintext, restart and strict-session gates. The existing sealed-box mode is available where personal session policy already permits it. Require the direct endpoint lane on both receive and send. For group-only peers, require forward secrecy, Protected Links, a direct route, a live group proof and an authorized scoped ratchet. The outer box and the existing signed `ScopedGroup` Secure wrapper bind the supplier, recipient and group. Add the three inner kinds to its exact-group allowlist. The capability probe remains the D-46 exception. The catch-up frames have no additional detached signature. Signed items retain their original author signatures. Membership and key checks use the exact endpoint identities and are repeated under the group lock on intake, when projecting a reply, and at final write admission. Discard queued work when its route, proof or authorization no longer holds. Unrecognized versions, unauthorized peers and non-direct traffic get no catch-up response. Reuse the direct route and session plumbing from `crates/pathweft-node/src/node/groupnet.rs:880–918` and `crates/pathweft-node/src/node/scoped.rs:1435–1485`. The current scoped allowlist and contact inner dispatcher are in `crates/pathweft-core/src/scoped_group.rs:145–201` and `crates/pathweft-node/src/node/groupmsg.rs:2334–2361`.

Advertise capability version 2 through the existing challenge/response. A matching response negotiates the minimum supported version, stored per pinned peer or per scoped pair. Version 1 remains sufficient for live delivery. A sender needs confirmed v2 to initiate a catch-up exchange. An eligible authenticated v2 request is sufficient to answer that request. A membership `version_hint` implies neither. A readiness trigger gets at most three v2 probes using the existing 12-second spacing and 60-second challenge expiry. A known v1 peer uses live delivery and is re-probed only on a later genuine readiness trigger or an owner-requested recheck, under the same budgets. The current probe is text-free and challenge-bound. It stores a Boolean and answers with the minimum version. Change `Support::probe` to re-probe for v2 on an eligible readiness trigger even when v1 support is already known. Its current Boolean short-circuit would suppress that probe. See `crates/pathweft-core/src/group_delivery.rs:68–86`, `crates/pathweft-node/src/node/groupmsg.rs:63–99, 543–591, 2250–2262` and `crates/pathweft-node/src/node/groupmsg/scoped_path.rs:809–851`.

Each frame is a strict JSON object with `kind`, `group_id` and `id`. The group identifier is a nonzero 32-byte value encoded as 64 lowercase hex digits. A message fingerprint is a 16-byte value encoded as exactly 22 canonical unpadded base64url characters. `id` is a fresh non-nil UUID in its canonical 36-character string form for each new logical request. A reply echoes the request ID. These are exchange IDs, independent of envelope IDs and delivery IDs. Nonces, session IDs and any protected link binding come from the existing wrappers. Signed byte strings use canonical unpadded base64url. All listed fields are required for their variant. Reject unknown or duplicate fields, invalid enums or encodings, integer overflow, excess counts, bad ordering and trailing data. Validate bounded structure and scope before signature or history work. The encoding reuses the existing ID and byte-string conventions in `crates/pathweft-core/src/secure.rs:34–64` and `crates/pathweft-core/src/group_delivery.rs:12–48`.

| Kind and variant | Additional fields and limits |
|---|---|
| `group_msg_have`, `mode:"ask"` | `after` (null or fingerprint), `known` (null or 64 lowercase hex digits). The first ask uses null `after` and may carry a known digest. A continuation echoes the last cursor and sets `known` to null. |
| `group_msg_have`, `mode:"page"` | `after`, `next` (null or the final fingerprint in this page), `state` (`page` or `same`), `items` (up to 8 fingerprints), and `digest` (null or 64 lowercase hex digits). Terminal pages have null `next` and the current projection digest. A `same` has null cursors, an empty list, and the matched digest. Intermediate pages set `digest` to null. |
| `group_msg_have`, `mode:"number"` | No further fields. The requester asks for its own highest retained, author-signed number. |
| `group_msg_have`, `mode:"number_reply"` | `proof` (null or `{"kind":"stub","wire":"…"}` or `{"kind":"retract","wire":"…"}`). The stub is the original signed message header. Each decoded proof is at most 300 B. The signed header supplies the author and number. |
| `group_msg_want` | `ids` (1–8 distinct fingerprints). |
| `group_msg_sync` | `items` (up to 3 variants below), `unavailable` and `deferred` (fingerprint lists). Each requested ID is accounted for once by a returned item, `unavailable`, or `deferred`. Items and status lists name only requested IDs. |

Items are `{"kind":"message","wire":"…"}` for a full message (≤830 B), `{"kind":"retract","wire":"…"}` for a standalone signed retract (≤300 B), or `{"kind":"retracted_stub","stub":"…","retract_wire":"…"}` for paired proof (≤300 B per field). Raw item bytes sum to at most 1,560 B, counting both parts of paired proof. The item satisfies the fingerprint of its message, standalone retract or target stub respectively. An embedded retract is also checked and may be applied, but cannot account for a second requested slot unless returned in its own slot. Sort lists of fingerprints by decoded bytes and use request order for response item selection. An exact-ID `unavailable` covers missing, pruned, unservable and ineligible history with the same shape. `deferred` only means an otherwise eligible item did not fit this batch. Pack in request order and return at least one eligible exact-ID item when any are available, since each fits alone. If more than one held record matches an exact fingerprint, reply `unavailable`. The item group, fingerprint and role must match when the receiver verifies the bytes. The existing core item limits are in `crates/pathweft-core/src/group/message.rs:22–46`.

Enforce a 3,072 B cap on compact encoded catch-up payloads, including inside the ratchet. A Have page or number reply is at most 768 B, a Want at most 512 B, and a Sync within `2,084 + 8 × 25 + 350 = 2,634` B, allowing for per-field base64 rounding, status IDs and JSON structure. For the 3,072 B inner cap, an 82 B ratchet header and 16 B ciphertext tag give a Secure JSON body under 4,388 B including 160 B of wrapper structure. The scoped signed wrapper fits in `5,851 + 768 = 6,619` B of outer plaintext, below 8,192 B. The box adds 16 B. With all ciphertext bytes rendered as three-digit JSON numbers, the direct frame is under `4 × 6,635 + 1,024 = 27,564` B, below 32,768 B. These are design budgets. Measure both contact modes, scoped first-flight and established frames, and worst-case envelope serialization in `size_bounds.rs`. Existing bounds and measurement patterns are in `crates/pathweft-core/src/secure.rs:17–24`, `crates/pathweft-core/src/scoped_group.rs:10`, `crates/pathweft-core/src/lib.rs:53–54`, `crates/pathweft-node/src/wire.rs:5` and `crates/pathweft-node/src/size_bounds.rs:963–970, 1064–1092`.

#### 4.2. Discovery, paging and send allowance

On startup, direct-route or session readiness, new signed membership evidence, or a newly missing reference, coalesce work and use one supplier at a time per group. On that path first let the existing membership exchange reach quiescence: no pending summary or queued answer work for the pair and an equal, complete or exhausted membership exchange. Missing required ancestry after an exhausted membership exchange remains a gap. Start message work only after saving the membership results. When relevant membership evidence commits later, wake the affected message work and re-Want its fingerprints. Read the existing exchange state for this gate; the current pending-summary and queued-count accessors are test-only. No new membership timer or outbox is needed. See `crates/pathweft-node/src/node/groupnet.rs:525–541, 603–609, 1214–1287, 1293–1379`.

For every Have ask, enumerate a fresh sorted projection and return the next eight distinct eligible fingerprints strictly greater than `after`. There is no responder snapshot, scan ID or restart response. The last page has null `next`. A continuation does not need the preceding request to be retained. The requester can stage up to 512 fingerprints so a Want can combine missing IDs from adjacent pages. A page that does not advance its cursor, repeats an ID, or exceeds that cap ends the pass. The upper bound is 256 full messages plus 256 records in the stub/retract partition (including 64 pending non-admin retracts). The 1 MiB file cap and eligibility can leave fewer servable records. See `crates/pathweft-node/src/groups/messages.rs:54–61, 764–768, 878–898, 1347–1373`.

Use SHA-256 over the ASCII domain `pathweft-group-msg-catalog-v1`, then the raw group ID, requester ID and sorted raw fingerprints. For an initial ask with the same digest, return `same`; for a terminal page return the digest of the current complete projection. The requester caches a digest only when the assembled IDs hash to that terminal digest and every ID is held or has a final disposition for the current local evidence. A store change behind the cursor can leave an unmatched digest. This schedules a fresh walk at the next eligible trigger after the cooldown, without restarting the current walk. A completed walk or `same` imposes a ten-minute cooldown on route-only triggers; exhausted attempts impose a one-hour cooldown on the same pair and group. Useful new membership evidence or a new missing reference can schedule the affected re-Wants without re-walking the catalog. Invalidate the known digest and relevant refusals when local evidence or authorization changes, and clear the relevant completed entry if a held reference becomes missing.

For each page, project only records the requester may receive in both the current and complete signed historical views. Check each component of a paired proof. Reuse historical lookups across pages by caching the membership result or refusal by exact canonical tip set and current membership revision. Store at most 512 such results per group, using membership bits for current members. Under the group lock read the bounded signed-header inputs and revision; perform history resolution outside the lock in work slices of up to 16 distinct tip sets, yielding between slices. One projection job per group runs at a time. Recheck the revision, block, key and route before admitting the reply. Discard a stale reply and let the existing request retry budget handle it. Hold the lock for the bounded metadata read and final checks, with no network I/O or historical reconstruction under it. Verify the local member’s historical eligibility on intake. An unresolved view, a current roster, a suppression floor or unanimous `unavailable` cannot prove a pre-join boundary. Use signed evidence when available and report established post-join gaps honestly (Decision 4 and GM-R11). Existing historical resolution is in `crates/pathweft-core/src/group/view.rs:481–522`.

- Use D-17 OQ-8’s **one Sync reply per 10 seconds per peer and group**, at most three items and 1,560 raw item bytes, and the shared receive ceiling of 128/hour (this spec lines 272–274 and 507, accepted in `PROJECT_PLAN.md:55`). In the shared admission counter, a valid Sync uses a slot only while the count is below 96, leaving 32 places for existing live traffic, including its existing query charges. The requester pauses new Wants when it reaches that level and wakes when a place expires. Recheck when a reply arrives since live traffic can use a slot in the meantime. An in-flight reply refused solely for quota can be re-requested when room returns, within the same attempt budget. D-45’s live replay exception stays on live deliveries. See `crates/pathweft-node/src/node/groupmsg.rs:312–367, 454–486`.
- Pace Have asks, Have replies and Wants in separate ten-second lanes. Give each peer/group 200 inbound and 200 outbound Have frames per rolling hour, including numbers: `64 page asks + 64 page replies + 64 for one full replacement walk + 8 for retries or reports` in each direction. Keep the final eight slots for retries and number reports. Further attempts wait for the hourly allowance. Give Wants 120 inbound and outbound slots per rolling hour per peer/group, including retries. Neither allowance spends membership credits. Scope, replay and request-binding checks run before charging. Enforce the approved malformed-frame threshold on catch-up intake and leave the existing live-pause defect for its own fix.
- Use a 45-second request timeout and at most three attempts per page or missing set across up to three eligible suppliers. Cap each trigger at three supplier passes, each at most 64 pages, 512 productive Sync answers and eight hours. A size-only `deferred` result must accompany progress. Keep one request outstanding per ratchet record, including across groups sharing a personal record. Bind each reply to that record. The request’s matching committed response permits the next logical request. On timeout a priority number check can take the next allowed attempt instead of a page retry, using the same saved credits. Give first-send number requests priority over a walk’s next request or retry, preserving its cursor. A responder can seal one reply to the latest eligible committed request. Work reserves an authorized route and a slot before sealing. There are no catch-up receipts, queued sealed retries or catch-up-induced resets.
- Persist a **four-send allowance** per ratchet record between committed receives. Three seals for an unanswered request plus one concurrent reply use all four. Add an optional `#[serde(default)]` spent counter, omit zero on disk, increment it in the same save as sealing, and reset it only with the committed receive on that record. A seal that never reaches the wire still spends credit. A restart reads the actual spent count. Use the existing 950 hard limit without a new total-send cutoff. For one admitted set of live rows the scoped budget is `84 + 192 + 4 = 280`, leaving 670 steps, and the personal group-row budget is `768 + 4 = 772`, leaving 178. Other traffic and later row sets still share the hard limit. An active full pass commits between request/response units, so its 576 successful sends per endpoint do not all count against one silent interval. See `crates/pathweft-node/src/sessions.rs:350–388, 2032–2048, 2684–2707, 3169–3173, 3620–3633` and `docs/groups-2c-design.md:461–476`.

**Catch-up timing.** Assume one reachable supplier, no live traffic, an empty hourly window, and completed membership catch-up. Walk the supplier’s eligible projection, including items already held locally, then pull missing IDs. Allow one ten-second slot per page and per Sync, including the first. Typical means three items per Sync; full-size means one. The 100 full-size copies hit the 96/hour Sync limit; replies 97–100 wait for the oldest slots to expire. Route setup, disk work, retries and live traffic can add time.

| Supplier items | Have pages | Missed | Typical | Full-size |
|---:|---:|---:|---:|---:|
| 100 | 13 | 20 | 3 min 20 s | 5 min 30 s |
| 100 | 13 | 50 | 5 min | 10 min 30 s |
| 100 | 13 | 100 | 7 min 50 s | 1 h 2 min 50 s |
| 256 | 32 | 20 | 6 min 30 s | 8 min 40 s |
| 256 | 32 | 50 | 8 min 10 s | 13 min 40 s |
| 256 | 32 | 100 | 11 min | 1 h 6 min |
| 512 | 64 | 20 | 11 min 50 s | 14 min |
| 512 | 64 | 50 | 13 min 30 s | 19 min |
| 512 | 64 | 100 | 16 min 20 s | 1 h 11 min 20 s |

The 512-item maximum at one per reply fits the eight-hour allowance on the same quiet path: 64 Have slots plus five full hourly windows and 32 final Sync slots (about 5 h 16 min). An unchanged repeat walk returns one `same` reply.

**Existing live-gate issue on main.** The live pause checks whether 20 malformed timestamps remain in a rolling hour. Exactly 20 malformed frames spread across 59 minutes can resume about one minute after the twentieth. The approved full hour is measured from the twentieth. Track the live defect separately. See `crates/pathweft-node/src/node/groupmsg.rs:256–262, 464–469, 480–485`.

#### 4.3. Witnesses, refused references and commit order

Keep the existing live refusal for a non-member author, with no receipt (`crates/pathweft-node/src/node/groupmsg.rs:2026–2041`). On Sync, verify each signed component’s historical authority. For a non-member author require a held, verified signed item from a currently eligible member whose `seen` directly cites the component fingerprint (D-43(2)). A supplier’s word, a catalog entry or a transitive reference is insufficient. An authorized retract or an already-held signed stub can witness. Pending candidates cannot prove one another. Store neither an unwitnessed item nor an item whose view is missing, including its wire or text. A forgotten stub is a retained signed header whose text and salt have been discarded after local forget. A bare forgotten or hidden stub can satisfy a reference locally. A bare stub never becomes a retract proof.

Keep at most 512 volatile refused fingerprints per group, deduplicated across suppliers, with disposition permanent or awaiting evidence. Proven pre-join and valid own-authored items are final refusals for that pass. A malformed item, bad signature, wrong fingerprint, or supplier `unavailable` only excludes that supplier for the requested fingerprint in the current pass. A bounded bit set in the same entry can record those suppliers so a bad reply cannot suppress another valid copy. An own-authored component supplied over Sync cannot be restored as a new local record. A separately requested and authorized third-party retract can still apply to an own target. Missing ancestry or witness defers the fingerprint only. Treat it as unavailable when the pass reaches quiescence without proof. Emit `group_msg_gap` for known post-join gaps once per fingerprint and evidence generation, without showing a known blocked author. Re-Want only after a new missing reference identifies that fingerprint or committed membership evidence can resolve it. A newly held eligible witness naming the fingerprint is such a reference. Clear the refusal when evidence changes or the item is acquired; repeated replies or link flaps alone never retry it. This requests approval to use references for the waiting case in D-17 OQ-8 and D-43(2), with no signed-body buffer or promotion receipts.

**Silent loss under D-43(2).** A genuine last message can remain missing if nobody saw it before removal, the eligible witness left or was pruned, the only surviving copy is unreachable or expired, or missing membership ancestry can no longer be obtained. If the only retained signal was a volatile refused fingerprint, restart or FIFO eviction of that entry can also remove the signal before a gap can be surfaced. Held signed references allow the gap to be rediscovered. Known post-join gaps get reported; a never-observed message cannot be counted.

Bind a reply to its current request, peer, route and group. Verify and stage eligible siblings under the normal store transaction, applying available retract proof before exposing targets. Save items durably, emit visible events for newly stored items, then commit the ratchet, following step 3a. Replayed stored IDs do not emit again. If storage fails, leave the ratchet uncommitted; if interrupted after storage but before notification, subsequent history reads still show the item. Sync earns no live receipt and does not confirm live outbox rows. See `crates/pathweft-node/src/groups/messages.rs:902–939, 942–953`, `crates/pathweft-node/src/node/groupmsg.rs:2089–2111` and `crates/pathweft-node/src/node.rs:4175–4183, 4316`.

#### 4.4. Re-join numbering and restart repair

As soon as a new own admission resolves, inspect the accepted signed membership effects in canonical order. Start the number check if this exact owner identity was admitted before and then removed or left before the current admission, even when the local forget note is missing. Treat an accepted create as admission. First admissions and ongoing admissions without this history do not wait. The resolved event IDs and membership effects are already available in `crates/pathweft-core/src/group/resolve.rs:94–104, 130–140, 226–243, 445–478`. Bind the completed check to the exact current admission event so a subsequent re-join or a changed resolution requires a new check.

**As built, 21 December 2026.** The membership commit wakes catch-up before scope cleanup, including invitation confirmations and summary merges. Startup scans held groups for unfinished checks. An owner send or retract (CLI) and a desktop app's send or retract wait outside the send lock for the durable result. The wait follows the collection's own deadline plus two seconds to save the result, because the deadline starts at the first registered request, which can come a little after the send; it never lasts more than 60 seconds after the send. The original 45-second deadline remains the upper bound. With no route or only failed peers on cooldown, the caller gets the waiting message immediately.

**Early completion with a known local floor.** At least one committed, authenticated answer is mandatory. Every member sent a request in this collection must answer before it can finish early. Route loss, exhausted retries and failure cooldowns leave unanswered requests outstanding. A member never sent a request does not count. After reading the store, the worker checks the maximum again and closes reply admission under the same lock. If the maximum rose or the store check failed, it uses the full window without repeating the read. If the local safeguard below is missing, it keeps collecting reports, including from late arrivals, for the full window.

Before signing, the message store durably reserves the number by advancing `next_seq`. After both saving and queueing succeed, this running node remembers that committed number N for the group (at most 256 groups). Starting a new reservation invalidates the previous entry. Early completion requires that entry, no verified report above N, and a fresh read under the group lock showing `max(next_seq - 1, last_seq) == N` with either `enqueued_through == N` or a positive forget note `last_seq == N`. A missing store starts at 1. After forget the matching note can therefore stand in for both files. An empty marker, a missing or evicted note without retained evidence, a failed read, or a restart without a fresh commit uses the full window. The admission is rechecked when saving the result.

A later member could have reported a higher number. Under normal writes the local reservation already covers everything this node signed. A coherent rollback of all local files is indistinguishable from older valid state, so matching disk files alone cannot shorten the check. Even the full window cannot guarantee detection of lost history if no answering peer holds it. A recipient retaining two distinct valid items with the same author and sequence records an `author_fork` conflict and keeps both by message ID. It ignores further forks for that pair. This detects a collision after signing and cannot prevent reuse.

Android serializes JNI requests on one worker, so no Android call waits in the node. Another Android app's group send or retract gets the waiting message at once, as before, and the check still starts. The built-in chat gets an unqueued `checking_numbers` deferral and checks the local `group_reach` answer every half second for up to 62 seconds; a full worker queue only delays the next check. One post per group waits at a time, so a chat reopened during the wait cannot send its draft twice. The field is true while checking, false if still owed but stalled, and absent when no check is owed. Only then does the controller submit the post once more through the usual authorization and signing checks. No post is saved for automatic retry after failure or restart. A post whose chat was closed during the wait is still sent if the check succeeds; if it fails, that draft is not restored. A chat screen that Android rebuilds during the wait (a change of dark mode, font size or display size), or a chat opened again within the wait, joins the waiting post: it shows the note, and once the post is queued it clears the draft the text field restored. Its callbacks are added to the earlier screen's, so a chat still open below keeps getting its answer; an answer no screen showed is dropped after the wait time (D-53 reviews, 21 December 2026). No peer message or file format changes.

Run one collection of up to 45 seconds from the first dispatch to all currently eligible reachable members (up to 24), using the existing request and retry budget. Give it priority over message walking. At the deadline finish only if at least one eligible peer answered with a verifiable signed report or an authenticated empty report. Take the highest verified reported number, the saved forget note and the already-reserved local number floor. An empty reply contributes no number. Requiring a reply shows a peer was actually checked; waiting for all members would let an absent peer lock the group. With no reply, show **“Waiting to check your old message numbers. Connect to another member to send.”** An explicit send or an eligible reachability change can reopen the bounded check under the same pacing and failure cooldown. Check the original author’s signature with the local owner key, group binding, valid signed header kind and checked sequence range. No report restores an own-authored item. If the only reachable peer has blocked the requester, an eligible pinned-contact peer gives the same empty report as a member with no proof. That reply completes the check using local floors. A blocked group-only route cannot reach this exchange and the sender waits for another reply.

Keep the D-43 bounded `message_notes` list in group-state v2. Add an optional `number_check` containing the checked admission ID and highest proven report floor, written together in a single private state save before reserving or signing. Permit `last_seq = 0` only on marker-only notes; `last_seq` remains the local forget floor and zero means absent. Read the saved report floor for signing separately from the outbox watermark. Recheck the current admission before applying a completed report. Forgetting clears the completion marker and preserves the local forget watermark; the existing 256-note eviction policy stays. An evicted marker can trigger a repeat check but does not lower a saved local reservation. Previously unknown note fields cause a downgrade refusal only once used. Current layout and validation are in `crates/pathweft-node/src/groups/admission.rs:85–92, 117–119, 155–172, 732–763`. Existing reservation and note application are at `crates/pathweft-node/src/groups/messages.rs:745–749, 1442–1454` and `crates/pathweft-node/src/groups/messages_api.rs:126–140`.

Seed `enqueued_through` from `max(existing_mark, local_forget_note)` before startup reconciliation reads own items. Preserve existing rows. A missing outbox uses that initial mark and persists it on the next outbox save. An interrupted local send saved above the mark still reconciles; a peer report or `next_seq` can pass such an item and never seeds the outbox. Refusing own-authored Sync items means there is no recovered-own origin field in the message store. Compare `crates/pathweft-node/src/groups/message_outbox.rs:538, 652–653, 928`, `crates/pathweft-node/src/groups/messages.rs:852–875` and `crates/pathweft-node/src/node/groupmsg.rs:1044–1118`.

#### 4.5. Retract and block behavior

| Arrival at the receiver | Outcome |
|---|---|
| Target, then a valid author or admin retract | Mark the held target, emit the retract event only if previously visible, and suppress text and salt on every future send. Keep the signed header and accepted proof. |
| Valid admin retract, then a target | Keep the early active proof for the target ID. A later valid target becomes a text-free tombstone and receives the normal receipt if it was a valid live delivery. |
| Non-admin retract, then a target | Hold the retract in the existing pending partition. Continue asking for the target. On arrival, apply the retract only if author matches, otherwise discard the unauthorized retract and accept the target normally. |
| Stub with retract, before or after the full target, or replayed | Verify both signed headers, historical views, target binding and independent witness requirements. Apply valid proof and record or update the target tombstone idempotently. Both components must pass the relevant gates. A suppressed target stays satisfied without a text pull. |
| Standalone retract and its paired copy appear in either order or in the same batch | Apply proven retracts first, deduplicate by signed IDs, and use the stub to settle target authorship when needed. An invalid or unresolved proof never hides another author's item. |
| Valid old target after local suppression evidence is pruned | Apply D-41: refuse at or below the retained suppression floor. The existing bounded floor table and early-retract proof have the known loss limits in Step 2 as built. Absence of suppression evidence is not signed proof of retraction. |

Recheck retract state when building every Sync, before final write, and in all live send, redelivery, reseal, repair and re-encryption paths. On a committed retract terminate the live rows for its target, release held packets and clear the author’s at-rest outbox wire (`Record.sealed`, sometimes called `wire_sealed`). Persist its existing v1 field as an empty byte string only for a terminal message record; retain its ID, sequence and delivery states. Never reopen empty wire or rebuild it from the message store. Existing v1 outbox loading checks row state and packets but does not require nonempty sealed bytes (`crates/pathweft-node/src/groups/message_outbox.rs:443–455, 478–483, 597–638`). Use the existing cancelled state for unfinished rows, retaining whether an earlier write could have escaped. Already committed writes are beyond recall. Synchronize final send admission with retract commit so a prepared packet cannot acquire a fresh write after retraction. Do not hold the group lock across connection establishment or a slow network write. Startup settles suppressed live rows before workers can write. If relevant store state cannot be checked, defer sending; row cancellation must be durable before suppression evidence can be pruned. Without held proof never serve previously retracted text. Existing store authority and proof mechanics are at `crates/pathweft-node/src/groups/messages.rs:881–898, 1017–1043, 1044–1167, 1178–1244`. The existing outbox send entry points include `crates/pathweft-node/src/node/groupmsg.rs:1427, 1516–1632, 1787` and `crates/pathweft-node/src/node/groupmsg/scoped_path.rs:374, 519, 627`.

D-6, D-17 and D-42 keep the existing narrow live exception for a blocked pinned contact, including a receipt for a valid stored hidden stub and the shared-group checks on probes and group-carrying handshakes. Do not pull from a blocked supplier. For an authenticated blocked pinned-contact requester in a currently shared group, answer with the normal empty projection (including its digest and normal pacing), the same per-ID `unavailable`, or a null number report. Admit only these typed, content-free replies through the existing authenticated shared-group block lane. No new handshake exception is required. Uniform responses avoid an explicit block signal, though someone who already knows what this peer holds might infer a change. Without a shared group, D-44 still forbids a probe reply. Group-only blocking already removes the authorized direct scope, so it cannot send cover replies. The blocker's own pinned-contact fan-out continues under D-42. An eligible supplier can serve a blocked author's signed item to a member with eligible history. On that member's intake, evaluate its own block list by the original author, per component and under the group lock, including when the supplier is group-only. Keep only signed headers and IDs for blocked new messages; omit them from app-visible lists and wakeups, and keep the record hidden after unblock. A bare hidden stub is local reference evidence; it is not advertised or served. An independently verified, eligible signed retract can accompany a hidden target stub as proof; the block itself is never proof. A blocked admin's authorized retract still updates group state. Remove the target from its next app read. Step 6 can refresh an already-running view with a content-free target update without exposing the blocked author or waking the app. A held hidden parent satisfies `seen`; a never-held fingerprint is an ordinary bounded unknown. Existing block gates and stub storage are at `crates/pathweft-node/src/node/groupmsg.rs:1881–1944, 2089–2101` and `crates/pathweft-node/src/groups/messages.rs:885–896, 1017–1032, 1225–1235`. The scoped live shortcut assumes an unblocked supplier-author; Sync must use per-author block evaluation (`crates/pathweft-node/src/groups/messages_api.rs:187–233`).

#### 4.6. Storage and lifecycle

Keep the message store and outbox at v1, with the existing item encoding, private storage, retention and caps. The optional group-state number marker and optional session credit field are the only new saved fields. Keep the existing group-state and session version numbers for this additive change, following D-44 and D-46, subject to the owner choice below. New readers accept absent fields. Older readers that deny unknown fields can refuse a file once an optional field is written. An explicit version bump is the alternative. Scrubbing the existing outbox wire needs no new field.

Keep one staged reference list and one refused-reference table per held group, each capped at 512, plus its historical-view cache, current request and latest digest and cooldown per eligible pair (up to 16 groups, 24 remote members each under existing group/member limits). Membership evidence invalidates the cache. Use FIFO eviction for refused references and retain no rejected wire. Route changes keep bounded pacing state. Removal, key refusal or group forget clears affected authorization and work; send credits remain tied to the saved ratchet. Restart clears volatile catalogs, refusals and cooldowns, while the persisted send allowance and re-join marker survive.

#### 4.7. Build and review in order

| Sub-step | Deliverable and verification |
|---|---|
| 4a | Desktop Have → Want → Sync on pinned and scoped paths, including signed standalone and paired retract proofs, current membership and history authorization, refusal of own-authored Sync items, and membership quiescence and re-Want after matching evidence. Add capability v2, stateless paging, digest matching, bounded historical resolution, the receive reserve, and persisted send credits. Requires owner questions 2 and 3 (the session field and new limits); the number-check answer does not gate this step. Exercise the one-hour desktop case with current authors, each eligible supplier alone, a third-member supplier, and a retract while the recipient is away. Step 4b extends that case to authors who have since been removed. Verify busy intake, concurrent walks, full-store paging, stale digest, cold restart, legacy v1 peers, non-direct drops and worst-case frame sizes. |
| 4b | Add D-43 Sync witness checks and evidence-triggered re-Wants using refused fingerprints only. Verify removed authors, missing ancestry, retained hidden/forgotten witnesses, no live receipts, and unavailable gaps after a pass. |
| 4c | Add the D-43 first-send check from the signed admission history, optional group-state completion marker and local forget-note outbox seed. Test re-join with and without a note, simultaneous walk and number work, blocked and lone peers, high signed reports, known-empty replies, and restart before and after reservation. |
| 4d | Finish D-6/D-17/D-42 live retract cleanup and blocked intake across entry points. Test cancelled retries and scrubbed outbox wire, crashes across both stores, retract arrival orders, empty/unavailable blocked-pinned replies with indistinguishable shape, missing group-only route, visibility and live receipts. Steps 6 and 7 expose app behavior and verify phones. |

Later work can add tip/sequence hints and range pulls if measurements justify them. The full walk is bounded by the sender’s retained eligible projection. A member’s ability to complete done-check 5 depends on an eligible reachable supplier holding the missed items or their proofs.

#### 4.8. Owner questions

1. **Sending after re-joining a group.** If no member answers the number check, should sending wait or use only your phone’s saved number? **Recommend waiting.** Reading still works, and one member’s reply, even an empty one, lets the phone finish checking. Sending without a reply can reuse an old number.
2. **Opening saved data in an older build.** Should we add the two saved values only when used and keep the current file versions until the next format change, or bump the group-state and session versions now? **Recommend optional values.** Group history and the outbox stay on version 1, group-state stays on version 2, and files that have never used the new values can still open in older builds. An older build can refuse files that contain the new values.
3. **How much catch-up work should a phone do at once?** Use the limits below, or start with tighter limits that can slow recovery on a spotty connection? **Recommend these limits.** They cover two phones checking each other’s history and leave space for live messages.
   - Wait 45 seconds for an answer. Try each request up to three times total, using at most three members and three passes per trigger. Stop each pass after eight hours, 64 pages, or 512 replies that add items. Gather re-join number replies for up to 45 seconds under §4.4.
   - Wait ten minutes after a completed walk before a reconnect alone can start another. Wait one hour after failed attempts to the same member. New evidence can trigger a targeted request. Keep up to 512 IDs from the walk, 512 refused IDs and 512 cached membership checks per group. For missing proof, keep the ID rather than the message, and check up to 16 different histories before yielding.
   - Give each member pair and group 200 list frames and 120 pull requests per direction per hour. Keep the last eight list slots for retries and number checks. Pace each list and pull lane at one frame every ten seconds. Allow three version checks per readiness trigger at the existing probe pace. Keep the already-agreed ten-second spacing between catch-up replies.
   - Let catch-up seal up to four packets on a session before a reply comes back. Pause new pulls when 96 of the existing 128 receive slots are in use, leaving 32 for live traffic.

D-24(2) is the precedent for approving new limits together. D-41 settles replay after pruning, D-42 settles the existing live block exception and scoped path, D-43 sets witnesses and re-join checking, and D-47 sets the MVP mailbox boundary.

#### As built (step 4a)

The shared node implements step 4a on desktop and in the Android Rust host:
capability version 2 through the existing challenge/response (a matching answer
stores the minimum version per pinned contact or scoped
pair; v1 peers keep live delivery and are re-probed for v2 only on a later genuine readiness
trigger, at most three probes per trigger under the existing 12 s spacing and 60 s challenge
expiry); typed `group_msg_have` (ask, page, number, number_reply), `group_msg_want` and
`group_msg_sync` frames with strict canonical encodings and the 3,072 B inner plus 768 B
Have/number, 512 B Want and 2,634 B Sync bounds; stateless Have paging over a freshly projected
catalog; catalog digest matching (`same` shortcut only on an initial ask matching the current
projection, cached only when the assembled ids hash to the terminal digest and every id is held
or genuinely final, never final only because a supplier was excluded); Want/Sync pulls with
three-item/1,560-byte packing in request order, standalone retract and paired stub+retract
proofs, retract-first application in the store transaction, current membership and signed
historical view authorization on projection and intake, own-authored Sync refusal, and the
pre-join boundary filter. It also includes the bounded per-group history cache (512 entries
keyed by membership revision and canonical tip set, resolved outside the group lock in yielded
slices of up to 16 distinct tip sets, one projection job per group), the shared receive reserve
(a valid Sync uses a shared admission slot only below 96 of 128; the requester pauses new Wants
at 96 and wakes when a slot expires), the four-seal persisted catch-up send credit per session
record (optional `catch_up_spent` field, omitted at zero, incremented in the same save as
sealing and reset only by a committed receive on that record), the receive-reply lane pacing and
hourly allowances (200 Have list frames each way with the last eight kept for retries/number
reports, 120 Want requests each way, 10 s lanes and 10 s Sync reply spacing), one outstanding
request per ratchet record across groups sharing a personal record, reply-to-record binding, the
45 s wait, three attempts across up to three suppliers and three passes per trigger with
per-supplier/per-fingerprint exclusions, 64-page/512-productive/8 h pass bounds, the 10 min
completed and 1 h failed cooldowns, and the refusal of catch-up on malformed or unauthorized
frames with the existing malformed-frame threshold. Catch-up replies are queued as request
descriptors, rebuilt right before sealing against current membership, block, route, history
authorization and retract state, expire 45 s after the request, and seal only on the exact
inbound receive record (otherwise the job is dropped without spending credit); walk send state
is registered before transmit, Sync items are stored before the ratchet commit, and walk effects,
events and refusals publish only after that commit. The membership revision bumps only when the
resolved event set or member map actually changes; evidence refresh is change-driven, catch-up
runs in its own task, and receive handlers release session guards before projection. Catch-up
uses only a checked direct group route (non-direct frames and Redelivery get no response;
see [4d](#as-built-steps-4b-to-4d) for blocked contacts). Outbound lane and hourly capacity
are reserved atomically before sealing. Inbound pacing is applied before projection. The last
eight Have slots are for retries and number checks only. Exhausted, full or paused sends wait
on a returned deadline or a receive commit notification. A supplier pass that ends with
unresolved ids (unavailable or a bad item)
rotates to the next eligible supplier in the same trigger up to three passes and three
suppliers. An unchanged second catalog cannot settle a gap left by the first supplier.
A staged page can advance only the exact request still awaiting it after receive commit.
Final refusals stay in a bounded table until real membership evidence changes, and an
own-authored or removed-author item is not re-pulled by a link flap alone. The design's
membership-first gate requires a completed or equal exchange with the supplier since the last
readiness before catch-up messages; `after` must echo the request and a NumberReply cannot
release a page-request reservation. A request that has not been sent waits for that exchange,
not for the 45 s answer. The walk keeps its cursor, attempts and passes and continues when the
supplier's matching summary arrives. The worker also checks once a second, which covers a lost
wake-up and repeats the summary at its normal pace if the supplier did not acknowledge it. If
another member is ready, it takes over: at once when the first one was never asked, otherwise
after one answer wait. A request held back for credit was not sent, so it does not count as
asked, and a number check in between does not restart the wait. The first member stays due for a
later pass. A visit in which nothing was asked does not count towards the three suppliers or
three passes. The message store, outbox and group-state file versions are unchanged. Step 4a
added the optional session field and the wire modes for number reports.
The [remaining steps](#as-built-steps-4b-to-4d) add the number check, witness rule, live
retract cleanup and the exception for empty replies to blocked contacts.

Final review fixes (step 4a): catch-up replies recheck the exact membership revision,
authorization and every Sync item's currently served bytes under the session lock immediately
before sealing, so a reply built before a removal, block or retract is dropped without sending
the body; a catch-up frame is direct only when it arrived over a Protected Link whose
authenticated peer key is the envelope's source: the link's authenticated handshake identity
when it has one, a pinned contact confirmed on that exact adapter link, or a fresh
group capability proof bound to that link (the existing scoped
capability wire format; scoped traffic already uses the same proof). A frame relayed through
another node arrives over that node's link, not the source's, so it gets no catch-up response.
Legacy plain links (and a frame with no Protected Link context) are never direct for catch-up:
requests get no response and our own walk does not ask over them, a known limit until D-4. The
catch-up gate requires the supplier's own
equal/completed membership evidence through a readiness request/ack summary exchange and the
send driver rechecks it before every Ask and Want; a quota-refused Sync is staged as a
post-commit effect that releases the request reservation, re-wants the ids and counts one
attempt toward the three-attempt limit; a waiting-for-receive walk has an answer-window
deadline that counts a failed attempt and rotates or ends after three, and a committed receive
clears it; unresolved fingerprints survive supplier rotation and are merged into the next
supplier's terminal page. A changed held set drops cached unresolved tip views while keeping
valid cached views.

While a signed membership update is in transit, a differing summary revokes
the previous match but keeps the request and acknowledgement timers. For the
same exchange, each member can queue eight readiness requests at least ten
seconds apart and earns one attempt back every three minutes, up to eight.
Acknowledgements have their own identical allowance, so unanswered requests
cannot block an answer to the other member. That allows at most 27 of each
kind per rolling hour of continuous waiting, leaving room for other summaries
within the receiver's 64 per sender and group. Coalescing an already queued
job costs no extra attempt.

This pacing is in memory for the current exchange. A new readiness, session
or local membership revision can start a fresh exchange immediately. The
receiver still enforces its own rolling limit across exchanges. Ordinary
membership events and their answers keep their existing pacing. The separate
four-seal limit on a scoped session record still applies across restarts.

**Signed references.** Only signed `seen` references to items missing from the
local store count as evidence of a gap. A new or increased count clears supplier
exclusions for that fingerprint, invalidates cached digests and cooldowns, and
queues eligible v2 members within the same three-pass limit. A reference alone
does not authorise a Want. The supplier must list the item first. A reply to a
held item does not restart catch-up.

The worker checks store changes after the active walk ends. A page prepared
before a live delivery cannot cancel a newly discovered gap, and a gap filled
by the rest of the walk needs no further check. With no direct supplier the
worker keeps the change pending without polling. A change to a pinned contact's
configured route wakes it, as does a nearby link change. This lets a live
message arrive through a relay while recovery waits for a direct link.

**Nearby links and simultaneous checks (15 December 2026).** With discovery and
Protected Links on, an anonymous adapter checks pinned contacts with a shared
group or pending invitation on link-up and when membership changes. A greeting
checks at most 32 candidates, rotating the starting point, with at most one
check per contact per link every ten seconds. Pending invitations also check
existing links directly, even when discovery picked a relay. Each encrypted
check is bound to the current handshake. The neighbour can see the number of
checks. A confirmed adapter hop names the exact open link; reusing its local
slot does not transfer the proof or authorise a pending write. Configured
routes keep precedence. A group-only route still requires its own proof.

When members become reachable together or during another check, the worker
keeps the unasked members of the current group and checks one at a time.
A signed membership change also queues members who stayed connected.
Both triggers use the three-pass limit. A reconnect during a cooldown schedules a wake
at the deadline. The final capability challenge can still be answered until
it expires. Losing the last direct route releases that contact's outstanding
request and pending replies without waiting for the answer timeout. If a
supplier exhausts its attempts waiting for a session receive, the worker
tries the next eligible supplier without waiting for more traffic.
Simultaneous walks use separate inbound Have request and reply clocks sharing
the same 200-frame hourly allowance, just as on send.

**Deviations and questions.**

- Resolved by implementation: §4.2/§4.3 supplier exclusion is per supplier and per fingerprint;
  an unavailable or bad item rotates to the next eligible supplier within the same trigger
  (tested), so the earlier single-supplier question is closed.
- `STEP4A-QUESTION` (non-blocking): §4.1 allows an owner-requested recheck of a known v1 peer's
  capability under the same probe budgets, but neither the design nor the repository names an
  owner command or request shape for it. Readiness-trigger re-probing is built; the owner
  recheck hook is left for the owner to name (a later owner command can call the same budgeted
  probe path).
- `STEP4A-QUESTION` (owner decision requested): a post-join message's signed `seen` list, a
  standalone retract's target ID, and a NumberProof header can carry IDs of pre-join items;
  signatures prevent stripping those IDs. Recommendation: accept this as a documented exception
  — identifiers only, never bodies. The pre-join test shows bodies are still withheld; no code
  strips or invents IDs inside signed objects.
- A plain contact catch-up request has no ratchet record to bind; its reply is plain and its
  pending descriptor expires with the requester's answer window. Ratcheted requests bind the
  reply to the same local session record and seal on that exact record while it can answer;
  scoped frames bind to the same scoped record.
- `have` and `want` modes are not in the plain scoped allowlist; on the scoped path catch-up
  travels only inside the scoped ratchet `Secure` wrapper, whose inner allowlist admits the
  three kinds only for the wrapper's exact group.

#### As built (steps 4b to 4d)

**4b — a former member's messages.** `MessageStore` checks the complete cited
view, historical access and signature before testing a witness. For each
component authored by a former member, the store as it stood **before** the
Sync batch must contain a signed direct citation by a currently eligible
member. A hidden or forgotten signed header and an authorized retract can
witness. A pending retract, an indirect citation and a sibling in the same
uncommitted batch cannot. A live copy from a former member still earns no
receipt.

The requester keeps one volatile FIFO entry per refused fingerprint, up to
512 per group. A missing copy or bad signature excludes that supplier only.
If a matched Sync is malformed or fails to account for the exact request,
only that supplier is excluded for the requested IDs, after receive commit.
Unrequested IDs in the reply never enter the refusal table.
A missing view or witness waits for evidence. The waiting entry for a pair
identifies which component needs a citation, even if that component is not
itself missing. No refused text, salt or signed bytes are saved. At the end
of the walk the worker checks the committed store again, including citations
that arrived during the walk. It can then retry the affected item. A link
flap alone does not clear the refusal.

For a historically verified item still missing a witness, or one below the
retained watermark, the node emits `group_msg_gap` once at quiescence for that
fingerprint and evidence generation. It suppresses the notice for a known
blocked author. A catalog listing or an `unavailable` reply alone proves
neither post-join access nor a pre-join boundary. Eviction or restart can
discard a volatile refusal. A later eligible supplier must still hold the item.

**4c — sending after a return.** A resolved removal or leave followed by the
same identity's current admission starts a number check, even without a local
forget note. The worker requests reports from eligible v2 peers in parallel
and gives the check priority over the next catalog request. The 45 seconds
start at first dispatch. Only matching, committed replies count. An empty
answer counts as contact; a number needs the owner's own valid signature.
The highest report is saved for that exact admission before signing is
allowed. Forget invalidates even an in-progress check for identical history.

Group-state v2 adds optional `message_notes[].number_check` with `admission`
and `report_floor`. A marker-only note has `last_seq: 0`. Signing takes the
maximum of local reservations, the forget note and the signed report floor.
Outbox repair uses only the local forget note and the existing outbox mark:
a peer report cannot skip a local send interrupted before enqueue. Old files
still load; an older build can refuse a file containing the new field.

**Interrupted forget.** Forget takes the send and group locks, saves the
last local number, then removes the outbox before either history file.
Failure to remove the outbox leaves both histories intact for a retry.
Startup handles the older order before admitting imports or live sends.
If both histories are gone and the local forget note covers the outbox
watermark and every row, startup finishes removing the outbox. Otherwise
a missing history permanently stops the surviving deliveries and releases
their packets. The orphan counts as group state until explicitly forgotten.
A surviving outbox can raise the local number kept on that later forget.

**4d — retractions and blocking.** The live worker and message store share
one outbox. Local, received and Sync retractions end unfinished target rows,
release their packets and clear `sealed` on the finished v1 message record.
Startup and later transactions settle surviving retraction evidence before
another write or pruning. If a new proof would disappear in the same save,
the outbox is scrubbed first. A failed store check defers a live send. Both
paths check the still-held packet under the group lock after dialing, then
release the lock before network I/O. A write already admitted can arrive.

An authenticated, blocked pinned contact sharing the exact group can request
only the ordinary empty projection, per-ID `unavailable` or a null number
report. The exception uses the same direct-link, session and pacing checks.
There is no pull from a blocked supplier or exception for a blocked group-only
route. A permitted third member can supply a blocked author's item. The
receiver keeps only a hidden signed stub for new text, including after
unblocking, and still applies an authorized admin retract. A bare hidden
stub is never advertised as proof.
