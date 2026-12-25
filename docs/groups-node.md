# Desktop group membership

The desktop node keeps a signed history of who joined, left, or changed role. It uses the [membership specification](groups-membership-spec.md) to calculate the member list from that history. The owner socket and desktop CLI can write and inspect events. Desktop nodes also send those events over direct connections to pinned contacts. A pinned contact is someone whose public identity the owner has saved.

## Commands

Start the node and use `pathweft group --socket CONTROL` followed by one of these commands. Replace `CONTROL` with the owner socket path. `GROUP` is the ID printed by `create` or `list`. `CONTACT` and `MEMBER` are node IDs. A channel is the dot-separated name signed into the group at creation.

| Command | Result |
|---|---|
| `create NAME CHANNEL` | Creates the group with this node as the first admin. |
| `list` | Lists readable local groups with an accepted create event. Each row shows the group ID, the signed group name from the accepted create event, whether the owner is currently a member, how many replacement keys wait for the owner's decision (`key_changes_pending`) and how many event IDs the log is missing (`missing`). |
| `show GROUP` | Shows the name, channel, whether the owner is a member, member roles and labels, who introduced each member, the event that added them, event counts, conflicts, and rejected events. |
| `add GROUP CONTACT [--label LABEL]` | Adds a pinned contact as a member. |
| `replace GROUP OLD NEW_CARD` | Signs and saves the key-change bundle. `OLD` is a current member ID and `NEW_CARD` is the text of an Identity v2 contact card. |
| `remove GROUP MEMBER` | Removes a member. |
| `promote GROUP MEMBER` | Makes a member an admin. |
| `demote GROUP MEMBER` | Makes an admin a member. |
| `leave GROUP` | Writes a leave event for this node. The last admin must promote someone before leaving. |
| `export GROUP` | Prints held events as hexadecimal strings, with parents before their children. Includes rejected events. |
| `keys [GROUP]` | Lists the replacement identities you can decide about, in one group or in every group, with the old and new identity, the verification codes, who introduced the replacement, and `pending`, `approved`, `rejected` or `verified`. With no group named, `skipped` counts the groups whose file could not be read. With a group named, an unreadable file is an error. |
| `keys approve GROUP OLD NEW EVENT` | Approves one exact introduction in this group only. |
| `keys reject GROUP OLD NEW EVENT` | Rejects it. The rejection is kept and is not asked again. |
| `forget GROUP` | Deletes this group's chat history, message outbox, membership file, saved routes, key decisions and reservation marks, and frees its place under the 16-group limit. Export first if you need the membership history; the export does not include chat text. If the group is busy, ask again after the operation finishes. It is an owner command only and no network message can start it. A public relay holds no group state, so its answer is `unknown group`. |
| `ingest GROUP CONTACT HEX [HEX …]` | Submits one to three exported copies as if sent by an unblocked pinned contact. Returns a verdict for each copy when it was handled. Use show for the final state after any waiting copies are processed. The event signer can differ from the contact supplying the copy. |
| `repair-import GROUP HEX [HEX …]` | Owner repair of a group this node already keeps. It takes one to three exported signed copies, with no contact. It is described under [Recovery and status](#recovery-and-status-step-5). |

For a manual transfer, export on the first node, then ingest the strings in order on the second node. The second node needs the first node as a pinned contact. For an unknown group, the first batch must begin with that group’s signed create event. This lets the owner import the history before the second node is added. This is a manual owner operation. For adding a recipient with their consent, use the invitation workflow below.

The owner socket commands are `group_create`, `group_list`, `group_show`, `group_add`, `group_replace`, `group_remove`, `group_promote`, `group_demote`, `group_leave`, `group_export`, `group_ingest`, `group_repair_import`, `group_keys`, `group_key_approve`, `group_key_reject` and `group_forget`, plus the invitation commands `group_invite`, `group_invite_import`, `group_invitations`, `group_invite_accept` and `group_invite_decline`. A `group_list` row carries `group`, `name` (the signed group name from the accepted create event; added in E-36), `owner_is_member`, `key_changes_pending` and `missing`; older clients ignore the added fields. `key_changes_pending` and `missing` come from the same sources as `group show`'s `key_changes.pending` and `counts.missing`, so the list needs no `group show` call per group. List, show, export and keys return pages within the existing socket frame size. The rows are given their final form first (`group show` and `group keys` add `old_blocked` and `new_blocked`, and `group_list` adds `name`, `key_changes_pending` and `missing`), and the pages are cut afterwards, so a full page still fits the frame. Pass the response's `next_start` as `start` to continue. The CLI reads all pages. In show output, each conflict event has a row. Rows with the same `conflict_index` belong to the same conflict. A `senior` flag marks the winning event in each pair of competing admin actions. Every row of an `author_fork` also has `accepted_adds_only` (E-74, D-67): `true` when every event of that fork is an accepted add that replaces nobody, as several invitations open at once in one group give them; `false` for any other author fork. Other kinds of conflict have no such field. Such a fork is harmless, because adds unite, and the Android app does not count its rows as conflicts ([why](groups-2c-design.md#several-invitations-in-one-group-e-74-17-december-2026)).

## Private state and reports

The owner's local decisions are kept in a second private file,
`<control>.groupstate.json`, next to the group folder. Version 2 saves the
owner, reservations for group IDs, key decisions and the invitation clock
floor. This node can read version 1. The ordinary group file format stays
at version 1. A store with an unsupported version, another owner or
damaged content stops the node. The node writes a private temporary file
and renames it before updating memory. The store holds up to 16,384 key
decisions and has a 6,298,112-byte read bound.

The node keeps a `<control>.groups` directory alongside its other private state. Each group has a version 1 JSON file named for its group ID. The header has `version`, `group` and `owner`. Each row in `held` has signed event bytes as hex in `wire`, the `arrival` sequence number, and a `signature_checked` flag. Rows in `waiting` keep the wire bytes, arrival order, sending contact and timing information. The `rates` map records recent batches, malformed copies and the start of a pause for each sending contact. The optional `owed` map lists, for each peer, the event IDs this node still has to send (see Sending and catching up). The node rejects unknown fields and versions when opening the file. List skips an unreadable group file and emits `group_state_unreadable`. It writes a private temporary file, syncs it to disk, and replaces the old file in one rename.

Section 7 sets the waiting limits of 64 events and 64 KiB per group, 16 per sending contact, and a seven-day age limit. A waiting copy claims no event ID. Section 10 sets the combined store bound of 4096 events. At that bound the node makes room by discarding the oldest rejected event first. A new event is refused when no rejected event can be removed. Section 1's 1024-event rule applies to the signed history each event cites. It does not reduce the store bound.

Section 10 also sets the intake limit of 64 batches per group and sender per hour. Twenty malformed copies in one hour cause a one-hour pause for that contact in that group. The node uses its wall clock once set. With an unset clock, it uses running time and starts a new intake window on each process start. A wrong-group copy or a copy with a bad signature counts as malformed for the sending contact in that group. A copy whose author is unknown after its ancestors arrive is held unchecked. It claims no event ID. Once the key is known, an authentic copy can replace an unchecked copy. A stored successful check can be reused for the same copy.

The node calculates the member list on a blocking worker thread. A separate lock for each group orders its changes and file writes. The saved event set and waiting list also record the last reported state. There are no separate report rows on disk. The file version covers the inputs from which reports are rebuilt. Restarting rebuilds that state without replaying its notifications. A crash after saving and before emitting the notices can lose those notices. The node reports new membership effects, conflicts, rejected copies, log limits and missing parents through its event stream. A late event can reverse a previously reported change. These notifications carry `retroactive: true`. A `log_gap` report means a parent is missing for now. Catch-up may supply it if another member still holds a copy. A reversal reports `by: null` when the events that changed acceptance have no single author.

## Group file limit and public relays

Added in E-7 part 2c, steps 1 and 2 (5 December 2026, decisions D-17 and D-24).

**The limit.** A node keeps at most 16 group files. Every kept file counts: active, pending, left, removed and unreadable ones. Nothing is deleted automatically, so a group the owner has left still takes its place until the owner deletes the file. There is no limit on total bytes for now. Only the owner can add a new group ID, by `create` or by `ingest` of an unknown group. Ordinary membership traffic for an unknown group is dropped before file work. Invitation admission can reserve a place for an unknown group but needs saved owner consent and a signed publication confirmation before it creates that group file. The check and the reservation of a place are one step under one lock, so two requests cannot both take the last place. A place is given back if the file is not saved. A reservation is also written to the private store before the first write. If the node stops in between, the next start clears the mark and removes any half-written temporary file for that group (`group_reservations_reconciled` reports the counts).

**Over the limit.** A node that already holds more than 16 files can still list, show, export, write to and import into the groups it has. Only new group IDs are refused. `group list` and the node status print the limit, the files kept, the reservations in flight and `over_limit`. The eight invitation slots count inside the same sixteen-group limit.

**Freeing a place.** `group forget GROUP` (D-28, D-43) saves the last local message number and removes the chat outbox before deleting membership and messages. It then clears routes, saved decisions and reservation marks. An old queued chat message cannot come back on re-import. Signed membership events already in the separate control outbox still leave it by delivery, cancellation or expiry. The node reports `group_forgotten` with the group ID. Forgetting the last group also clears the shared receipt cache.

If the group is busy or an invitation to this node holds its place, finish that operation first. The invitations this node sent for the group close with the forget, as expired (E-66), and also when this node leaves the group (E-74): an inviter who is no member can never publish their adds, and each would hold one of the node's eight places for up to seven days. An unreadable group file can still be forgotten. If cleanup is interrupted, retry `group forget`. At startup the node [checks surviving outboxes](group-messages-spec.md#as-built-steps-4b-to-4d) before any worker can deliver a copy. It also clears routes for missing groups.

**File names.** A group file is named by exactly 64 lowercase hexadecimal digits and `.json`. The node writes only such names. A file with an uppercase name is not opened, so it is not counted, listed, offered to the relay check or reported as unreadable. The same applies to saved decisions: the store refuses an event ID that is not lowercase.

**Failed saves.** A save can report an error after the file was already replaced (the folder sync after the rename failed). The node then compares the file with what it wrote. If they match, the save counts as done: the place stays taken, the memory keeps what the file holds and a later save cannot drop the change. If the save failed before the rename, the old file is still in place and the error is reported. The private store is handled the same way, and after a failed store write it is read back so the memory matches the disk.

**Public relays.** A node with `public_relay` on is a dedicated relay and keeps no personal group state. It refuses to start if it has any group file (counted by file name, so an unreadable file counts too), a message store or chat outbox, any saved group key decision or reservation, any saved group receipt (a non-empty `<control>.group-receipts` file), or any saved group route. The error gives counts only, never an ID. An unreadable store, receipts file or route file also stops it. A relay does no work on the group files at all: it does not read the receipts file, discard its temporary file or answer a group receipt request. To turn a former group node into a relay, run `group forget` for each group while `public_relay` is off, then change the setting and restart. While it runs, every group request is refused before anything is read or written. That covers create, list, show, export, add, replace, remove, promote, demote, leave, ingest and the key commands. Relaying opaque packets continues as before.

## Replacement keys

Added in E-7 part 2c, step 2. A member's key is never changed in place. An admin writes `remove(old)`, then `add(new, replaces = old)`, and if the old key was an admin, `promote(new)`. The log accepts the replacement so everyone ends with the same member list. The owner's node adds a second, local question: does the owner accept this new identity? Until the owner answers, the replacement is `pending`.

An admin can run `pathweft group --socket CONTROL replace GROUP OLD NEW_CARD` to sign the whole key change in one command. The owner socket accepts `group_replace` with `group`, `old` and `new_card`. The replacement keeps the old member's group label and role. The card supplies the new public identity. The admin's node saves approval for that exact add before saving the bundle, so `group keys` shows `approved` there, including after restart. Every other node applies its own decision. The command makes no contact-book entry. The ordinary membership rules still apply, including the rule against removing oneself and the history limits. If an event fails its checks, the saved log stays as it was. A successful response lists the signed event IDs in order in `events`. The node queues the bundle as one batch for each eligible pinned contact through the existing direct exchange. Saved owed marks support retries if queueing fails.

**What the node knows about each member.** From the checked group log the node derives, for every current member, the full public identity (both keys), the event that introduced them and the admin who signed it. A group-only peer is a member who is not a pinned contact. It keeps this record per group. A contact label is only a hint: the same label with different keys is a different identity.

**The decision.** A decision names the exact introduction: the group, the old ID, the new ID and the add event ID. The node checks that this add is held, was accepted by the resolver, has a checked signature and is still the current introduction of the new ID in this group. Anything else is refused, and the owner must be a current member and cannot decide about their own identity. Approval is for that group only. It does not touch the contact book, another group or the block list, and it does not change the group file or its signed events. If an admin later removes the replacement and adds it again, that is a new add event and a new question; the old decision stays listed as not current. A rejection is kept in the private store and is not asked again for the same introduction, whether a retry, a late event or a restart brings it back (the `key_changed_pending` notice is not repeated). The owner can still approve a rejected introduction on purpose.

A late event can take a decided add out of the member list and a later event can bring the same add back. The saved decision then applies again without a new question. The node says so once, with the notice `key_decision_restored` (group, old, new, add event and the saved state, `approved` or `rejected`). It does not repeat when the same events arrive again or after a restart. A pinned contact with exactly the introduced identity counts as settled too: no `key_changed_pending` notice is sent for it.

**Pinning.** If the owner pins the exact new identity as a contact (the existing card or code flow), the state shows `verified`. A saved approval or rejection takes priority over this.

**Blocked identities.** Key rows, `group show` and the decision result carry `old_blocked` and `new_blocked`. If the old identity is blocked, the owner sees that and decides whether to block the new one. The node never edits the block list.

**Membership traffic.** The existing network path serves pinned, unblocked contacts. An explicit refusal stops group data for that exact replacement while its add event is current. This includes previously saved copies. A pending replacement has no access through its current add. A saved receipt from the legacy path may lack a group ID. The node withholds a reply to that cached receipt if a current replacement for the peer is pending or rejected in a readable group. An unreadable group file alone does not stop these replies. Live exchange with group-only peers is still pending. The `not asked again` rule for a late event is checked by a unit test of the filter and by an end-to-end test in which a late event takes a decided add out of the group and another brings it back. The states are shown in `group show` (`key_changes` counts, a `key` object on each replacement member, and the full `identity` of every member), in `group keys` and in the node status (`group_state.keys` counts pending, approved, rejected and verified keys and group-only peers, and `groups_checked` says how many groups those counts cover). The node loads every readable group's key state on a blocking worker during startup, before it handles traffic or retries saved copies (D-28 question 7). A group file that cannot be read is not counted. `group keys` and the status answer from this memory, which a save refreshes, so a request resolves no log and reads no file for a group already loaded. The status never waits for the store's file sync: it takes one snapshot of the decisions and holds no lock while it reads them.

## Sending and catching up

A local membership change saves first. It then queues one sealed copy for each pinned, unblocked contact in the old or new member list. This includes a member who was just removed. Later changes use the new member list. When there is no outbox space, the local change still succeeds. A copy that cannot be queued, or that was lost in a crash after the log was saved, is remembered as an owed publication: a durable mark of at most 12 event IDs for each peer (the four live copies of three events that a peer may hold), kept in the group file for at most 256 peers. The node retries owed publications at start-up and on its one-minute tick, and it clears a mark once the copies are queued. A removed peer is still told of its removal this way. Events owed beyond the 12 are left to the summary exchange.

**Passing a removal on (E-70, D-65).** A member also tells its contacts of their removal by somebody else. When an event batch from the network makes this node accept a signed removal of a member who is its pinned contact, while this node is still a member, the node owes that contact the removal (an owed mark as above, for that one event, saved with the log) and sends it at once through the outbox, once. Only the removal is sent, never what came after it; a blocked contact gets it only after an unblock. Before the mark is sent, the node checks again that the removal is still accepted and the contact still no member; if they were added again or the removal lost a conflict, the mark is dropped unsent. The node also cancels a queued pass-on copy if either happens. It cannot recall a write already underway. A sender who supplied only a missing parent still gets the removal (E-76). The removed member checks it like any other copy. If it lacks an event the removal cites, it asks with its summary, and a member answers a removed contact's summary only from the removal and the events it cites (never with its own summary). See [the design](groups-2c-design.md#a-removal-reaches-the-removed-person-e-70-d-65).

Membership traffic uses a direct contact route. Honest nodes send it with no further hops available, so a relay cannot forward it. A receiver treats `remaining_hops == 0` as a hint that a packet came straight from its sender, not as a security boundary: it only shows the packet reached the end of its path. A pinned contact who sends a group payload with a larger hop budget through a relay is still accepted, because the payload is authenticated and every membership check still applies. The node uses the contact's forward-secrecy session when available. Otherwise the normal pairwise encryption protects the payload. Membership traffic never goes into a relay mailbox. The owner outbox has 64 slots. Each contact can have up to four live group event batches across all groups. Group copies never take the last 32 slots: 16 stay free so forward-secrecy hellos can still be queued, and 16 stay free for the owner's own messages. A copy can wait up to 24 hours. A delivered, expired or cancelled group copy leaves the outbox by itself, because its signed events already live in the group log. The owner confirmed this automatic removal on 5 December 2026 (D-23). A group batch that is too large for the outbox's redelivery wrapper is resent as the same sealed batch, instead of failing. The receiver already spots repeats and answers with its receipt again.

A node accepts network events for a group it already holds. The sender must be a pinned, unblocked contact. The sender must be a current member, or be named by a create or add event the node holds whose signature was checked and whose admin authority the resolver accepted. An add that is still waiting for its parents, or that the resolver rejected (for example one written by a non-admin), does not make the named contact eligible. The block list is checked again once the group lock is taken, so a block that arrives while a batch waits stops it before anything is saved. Each event still goes through the same signature and authority checks as manual ingest. Before the log file is read, each events payload is charged to the sender against the intake limit of 64 per group and sender per hour, counted in memory. A summary payload has its own allowance of 64 per group and sender per hour, so summaries cannot use up the allowance for event batches. The node also keeps an in-memory index of the groups it holds, filled from the group file names at start-up and updated when a group is created or removed. A payload that names an unknown group is dropped before any thread or file work, with no new number. A direct event batch for such a group that came over a forward-secret session is dropped before the session is saved, so its key is not used up: a new member can get the admin's copy of its own add before it has saved its join, and the resend of that same copy is taken in once the group is held (E-64). The same holds for a direct event batch that an hourly limit refuses (`rate_limit`: the allowance in memory, the group file's count for that sender, or the cap on senders with recent activity): nothing of it is kept and its key is not used up, so a resend of that same copy is taken in once the limit allows it (E-65). A batch from a sender that the group file ignores after malformed input (`contact_ignored`) still uses up its key. The node also keeps the member set and the introduced identities of each group it has handled in memory, and drops a sender that cannot be known (`non_member`) before the file is read and the log is resolved. This is only a pre-filter: the exact checks still run on the resolved log. The first payload for a group after a restart reads the file once to fill that memory. The node sends a receipt for a batch it can keep, including copies already seen and copies waiting for parents. A batch with a dropped copy gets no receipt. If the sender asks again after a restart, the receiver can answer from its saved recent receipts.

`GroupHave` is a short summary of the held log. It carries the total count, a SHA-256 digest (a fingerprint of all held event IDs in sorted order), up to eight tips (events with no held children), the supported log version, and a page cursor `after`. The cursor is the ID of the last event of the last batch the asker received from this peer, or all zeros at the start of an exchange. The answer continues behind the cursor in its own canonical order, and starts once from the front if nothing is left behind it. A batch that held only events the asker already had still moves the cursor, so a log with more than eight tips cannot stall. Version 1 nodes send a hint of 1 and accept hints from 1 through 255. Matching counts and digests end the exchange. A reply sends up to 12 missing events, three per batch, including rejected events the receiver may need to resolve the log. A peer may answer once per group every 10 seconds. The node does not answer the same summary again while its own log is unchanged (`repeat_summary`). It keeps the fingerprints of completed answers in a cache of at most 64 per peer and group, so the repeat is still recognised after the 10-second spacing and after the idle row is dropped. A new session with that peer, or a change to the local log, clears the cache. A plain summary that arrives without a session counts as seen, so a replay is dropped. An answer that could not be fully queued is retried without queueing the events that still have a live copy. A chunk whose copy was cancelled or expired is sent again. In the worst case, a newcomer needs about 342 batches of three events for a near-full 1,024-event history. At 64 batches per hour that takes about five to six hours. Snapshots, a later feature, are the planned fix. It also shares its own summary if it cannot find one of the other peer's tips. A node sends a summary when a session becomes established, on startup for a group file idle more than seven days, or after receiving events that are waiting for parents. Progress can trigger another summary to request the next batch. Both peers must be current members for this summary exchange. A summary naming a group where the owner or the sender is not a current member is dropped before the log file is read. The one exception (E-70) is a summary from a pinned contact whose removal the log holds: a member answers it only with that removal and the events it cites. The node announces a group only to peers who are current members of it.

The node's status shows sent and received membership payloads, the summaries among them, and counts by drop reason under `group_network`. A control message or receipt first checks that a direct route exists. Only then does it take a ratchet message number, and a message that is not sent gives its number back, as an ordinary text does. The recent receipt cache is a version 1 file kept private, written off the executor before a receipt is sent. The in-memory view of who is a member changes only after the log has been saved. When it is full, the peer holding the most entries loses its oldest one, so one peer cannot push out another's. Group reports appear on the usual event stream. A full batch using each event's entire wire budget fits the 4,096-byte inner limit. The test measured 2,247 bytes before ratchet encryption and 3,441 bytes in the outer encrypted box for a first flight with a hello key. The worst-case mailbox crossover is 3,968 bytes of outer ciphertext. The mailbox measurement checks size only. A full batch can exceed the size of the outbox's redelivery wrapper. Such a batch is resent directly as the same sealed batch, and the receipt request still fits. A later summary exchange can also repair a missed batch.

The desktop CLI uses the same commands as before. Manual ingest remains an owner tool for importing a group. The later sections describe invitations, direct exchanges with members outside the contact book and live group messages. For the phone controls see [Android group chat](android.md#built-in-group-chat-15-december-2026). If both admins removed each other while apart, their queued copies can still reach each other. Once both copies are gone, neither side starts a general summary exchange with the admin it currently considers removed. That recovery is left to E-7 part 2c. The cap on the number of group files is described above. Eviction at the 4096-event bound stays oldest-rejected-first for version 1.

The ordinary Python transcript test replays every fixture of at most 64 events and reopens the saved file after every packet of its first replay (the write skips the disk sync, which the storage tests cover). The two largest fixtures run only in the ignored full-size replay, which does the same reopening and takes over a minute: `cargo test -p pathweft-node group_intake_python_transcript_full_size -- --ignored`.

## Recovery and status (step 5)

The design is in the [Step 5 addendum](groups-2c-design.md#step-5-recovery-and-status-addendum). This section describes what the desktop node does. It is built for the desktop node and CLI only. Android has none of it.

### Repair import

Use `pathweft group --socket CONTROL repair-import GROUP HEX [HEX …]`. Copy the hexadecimal strings from `group export` on another node. Give parents before their children. Skip the signed create, because this node already holds it.

Repair import is for a group this node already keeps and that has an accepted signed create. It takes no contact and opens no network path. `ingest` is different: it needs a pinned, unblocked contact and can start a group from a signed create. Repair import refuses an unknown group, a group the node does not hold, and a group with no accepted create. An owner who left, or was removed, can still repair the retained log. A node with `public_relay` on refuses it.

Each call takes one to three copies. More or fewer is a request error. Each copy must be at most 520 bytes. A copy over that size gets the verdict `malformed` with the reason `oversize`. A string that is not hexadecimal is one `malformed` copy (reason `bad_base64`): it is reported and charged, and the other copies in the batch are still handled. A copy for another group gets `invalid` with `wrong_group`, and a bad signature gets `invalid` with `bad_signature`.

The copies go through the normal log intake. The checks, the waiting list and the rule that settles competing events (RESOLVE) are the same as for a copy that arrives from the network. The cost is charged to this node's own identity, under the same per-supplier limits as any other sender: 64 batches per hour, 20 malformed copies, and 16 copies waiting for a parent from one supplier. The owner is paused for one hour after 20 malformed copies, as any other sender would be. Existing limits are unchanged. The saved history keeps one row per contact at most (256). If every one of those rows is still active, a sender with no row yet, including the owner for a repair, is refused until a row goes idle, so the group file always stays readable. An owner request (repair or ingest) gets the error `too many senders with recent activity`. A contact's copy that arrives over the network is dropped as `rate_limit`.

The answer has `group`, `verdicts` (one row per copy, each with a `verdict` such as `accepted`, `rejected`, `duplicate`, `buffered` (waiting for a parent), `invalid` or `malformed`, and often a `reason`), `waiting` (the copies waiting for a missing parent) and `missing` (the count of distinct missing event IDs). Two waiting copies that name the same missing parent give `waiting` 2 and `missing` 1. A copy that waits claims no event ID until its parents are found.

Repair import saves the original signed bytes in the existing group file. It adds no group file and uses no extra place under the 16-group limit. The usual cleanup runs for anyone who loses access. It creates no route, session, receipt, owed publication or catch-up for a removed peer, and it starts no exchange by itself, including after a restart. A later exchange has to pass the usual member, key and route checks.

If the retained history still lacks both signed removals of a mutual-removal duel, nothing can be invented. The log stays as it is. A `missing` count of 0 means no known gap. It does not prove the history is complete. A new signature or time cannot replace a lost event.

### What `group show` adds

`show` now describes the local node's own position:

- Each member row has `exchange`: `self`, `blocked`, `key_not_approved`, `routed`, `no_route` or `needs_protected_links`. A member who is not the local device and has no route counts in `members_without_route`. A blocked member or one waiting for a key decision does not. When the owner is not a member, the rows say `inactive`.
- `invitations` lists the invitation phases for this group. Each row has `offer`, `outbound`, `phase` and `expires_ms`.
- `capacity` shows `group_places`, `pending_invitations` and `closed_invitations`, each with `used` and `limit`: 16 group places, 8 pending invitations and 8 closed invitations. Each group ID counts once, including one with only a reservation and one whose file cannot be read. Closed invitations use neither a group place nor a pending slot. If older files put the node above 16, the real number is shown.
- `counts` has `missing` next to `waiting`. Each missing event ID has one `log_gap` report row, and each conflict row says whether the rules `accepted` it.
- `key_changes` counts pending, approved, rejected and verified replacement keys, as before.

The rows still go out in pages that fit the control frame. These fields are about the local node, so two nodes that share a group show different values for them.

### Node status

The `group_network` section of the node status has `capacity` (the same three counts), `invitations` (`inbound`, `outbound`, `closed`, `unreadable`, `refused`, `limit`, and since E-74 `group_limit`, the open invitations one group may have, and `member_limit`, the places that a group's members and open invitations share; the same object appears as the top-level `group_invitations` in the node status), and across all readable groups: `keys` (`pending`, `approved`, `rejected`, `verified`), `members_without_route`, `waiting` and `missing`. `refused` is the number of unsolicited offers refused by the D-38 cutoff since this node started (E-36). It is kept in memory only, resets on restart, writes nothing and holds nothing about the sender: one count, no rows. `groups_checked` says how many readable groups these counters cover. A group the node could not read is not in them, but it still counts under `capacity`. The numbers come from the checked logs held in memory, so reading status does not read any file.

### Group status for apps

A desktop app can read a short status of its own groups when the owner has given it the groups permission. See [Interface for other apps](app-interface.md#group-status-for-apps-d-39).

## Group-only members (E-7 part 2c, step 3, 5 December 2026)

A group-only member is a current member of a group who is not a pinned contact. The desktop node can now exchange membership events with such a member, over a direct Protected Link, for one group at a time. It needs `protected_links: true` on both nodes. With Protected Links off there is no group-only exchange, and the node status says `protected_links_required` under `group_only_exchange`.

| Command | Result |
|---|---|
| `route GROUP PEER ADDRESS` | Gives the direct address of a group-only member for this group. The member must already be a current member, not blocked and not a pinned contact. The route is saved and loaded on restart. |
| `route-clear GROUP PEER` | Removes that route. |
| `route-status GROUP PEER` | Shows whether the route and group session are ready. |

The owner socket commands are `group_route` and `group_route_clear`. A route is also the opt-in to receive: a node accepts a proof or a packet from a group-only member only for a group and member it holds a route for, so both sides must give a route to each other. Without one the packet is dropped (`no_route`), and the status shows `exchange: "no_routes"` instead of `enabled`. After a route exists, the node puts a signed capability on the link ahead of each packet it sends, and the two nodes then exchange summaries and events as pinned contacts do. The node status shows `group_only_exchange` with the routes, the packets sent and received, and the proofs accepted. Everything stops for a member at once when they are removed, blocked, rejected as a replacement, or the group is forgotten. Their route, queued copies, session, exchange state and link proofs are removed. Unblocking does not bring cancelled copies back.

A removed group-only member gets one removal notice for the group. It uses
an open link to the member's route and a proof the member gave during this
run. If the send is skipped and the sealed packet is ready, the node retries
once on the next one-minute tick over that same open connection (D-36).
The notice creates no new connection, outbox row or saved retry. The status
counts attempts that could not send as `removal_notice_skipped`. Pinned
contacts receive their removal through the ordinary outbox (D-23), also from
other members who pin them (E-70).

Only membership events, summaries, receipts and receipt queries use this path.
On desktop, enable `forward_secrecy` on both nodes to use a separate group
session. Each session has its own message keys, and it deletes old keys as
the session advances. The bootstrap packets use the Protected Link and the
member's long-term key. Once the receiver has accepted ratchet traffic, it
refuses membership traffic that uses only the bootstrap protection. If there
is no room to start a new ratchet, membership traffic can still use the
sealed format before that first valid ratchet packet. The outbox keeps the
sealed copy on disk until delivery is confirmed.

`pathweft group route-status GROUP PEER` shows that pair's
`forward_secrecy` value. Clearing a route stops exchange immediately
and keeps the session while the member remains eligible. Turning
`protected_links` off deletes all saved group sessions at the first cleanup
pass, including when `forward_secrecy` is also off. After restart the direct
address is already available. A new connection must still prove the group
before exchanging packets. A removal notice uses the group session if one is
available. See [group-scoped sessions](sessions.md#live-group-scoped-sessions).

Saved routes live in the private version 1 `<control>.group-routes.json`
file beside the other group state. It holds up to 25 routes per group across
16 groups. The node checks it on a background worker before serving traffic.
A node without the file starts with zero routes. An unreadable file is kept
and startup stops. Clearing a route saves the change. The regular cleanup
removes routes that no longer pass the group checks, and `group forget`
removes that group's routes. An empty file is allowed in public relay mode.

See [the invitation protocol and storage rules](groups-2c-design.md#step-4-wire-storage-and-limits-addendum).

## Invite a member

On TCP, two pinned contacts use direct routes, with either Protected Links or the legacy
contact transport. Set the route's `expected_peer` to the destination's
pinned public identity in the node configuration. A stranger invitation requires Protected Links. To invite someone outside
your contact book, ask them for their public contact card. The invitation
uses that exact card for this group offer alone.

With discovery and Protected Links on, two pinned contacts without configured
routes can also use a live nearby adapter, such as Android's Bluetooth link.
Discovery can point to a relay even when the recipient is nearby. For a
pending invitation the node checks the live adapters directly. Only the
intended contact can answer the check on that exact connection. Until then
the offer waits. The same confirmed connection can carry direct membership
updates, their receipts and message catch-up. Closing it loses the
confirmation, even when the next link has the same local address. The check
does not pin a stranger, grant membership, or set a route for a group-only member.

| Command | What it does |
| --- | --- |
| `pathweft group invite GROUP --contact CONTACT` | Stage an add and offer it to a pinned contact. |
| `pathweft group invite GROUP --card CARD [--via ADDRESS]` | Print the invitation reference to share, for example as a QR code. Give the inviter's reachable address when the node cannot infer it from its listen address. |
| `pathweft group invite-import REFERENCE [--via ADDRESS]` | Set up a single invitation exchange with the inviter. Use `--via` if you need to supply the inviter's address. |
| `pathweft group invitations` | List offers, their expiry, whether each offer is ready and the exact proposed add event ID (`add_event_id`, 64 lowercase hex digits, or null until the signed offer is known). |
| `pathweft group invite-accept GROUP OFFER [--add-event-id HEX]` | Save consent for the offered add. The node joins after the inviter confirms that add. With `--add-event-id`, or the owner request's optional `add_event_id`, the node compares it with the stage's current add event under the invitation lock before signing and refuses with a clear error if it differs. A client that sends none keeps the earlier behaviour. |
| `pathweft group invite-decline GROUP OFFER` | Discard staged proof and close the offer. If the inviter already published the add, send a signed leave. |

Both forms of `group invite` accept `--lifetime-ms`. The owner socket uses
the optional `lifetime_ms` field. Give a positive duration in milliseconds,
up to seven days. Omitting it gives seven days.

A proof is the signed membership history that supports the proposed add.
The recipient checks the proposed add's contents and ID before it asks the
owner to accept. The inviter keeps the add's signature until it confirms
publication.
The node checks it before showing the signed name, app channel and member
IDs. Each row of `group_invitations` (the `pathweft group invitations`
answer) has `group`, `offer`, `peer`, `outbound`, `phase`, `expires_ms`,
`preview` and `add_event_id`: the exact proposed add event ID as 64 lowercase
hex digits, or null while the signed offer is not known yet (E-36, owner
decision D-40). The same answer carries the in-memory `refused` count.
`group_invite_accept` accepts an optional `add_event_id` from the reviewed
row; when it is present and the stage's current add event differs, the node
refuses before signing anything. A client that omits it keeps the earlier
behaviour. While it is collecting proof, a new group stays outside the normal group
list. A retained group stays readable. Only the owner can decide an offer. Large proofs arrive over multiple
requests. A peer can make 64 requests per hour, at least ten seconds apart. The same allowance applies to offers, proof requests, acceptance and decline. A delivered offer stops being sent while it waits for a decision.

**Inviting someone back (D-82).** A former member can receive a direct
offer or import a reference while keeping the group. After checking the
proof alone, the node checks it against the local log. A ready preview
can include `former` set to `removed` or `left`. A conflict closes the
offer with `preview.reason` set to `retained_history_conflicts`. The
recipient can forget the group and request a fresh offer, losing local
history. A competing current membership gives `already_member`. A full local store
gives `group_store_full` at preview or confirmation.

Confirmation appends missing events and the exact accepted add in one
save, including a missed removal. If another path already brought the
add, the node checks the current membership. If another add already put
the recipient back and still wins, the invitation closes as joined with
`already_member` and no further save. If the recipient remains out, the
invitation ends as `stale`. The chat and its sequence numbers survive.
The usual first-send number check still applies. Catch-up offers only
items from the requester's current membership period. On a return, `group_show`
reports the inviter in `owner_returned_by` so the chat can mark the gap.

The node keeps up to eight invitation slots. An invitation and an existing
file for the same group together count as one of the sixteen group places.
A contact can hold one unsolicited incoming invitation. This per-contact rule
does not count offers you send or references you import. Decline, expiry,
joining and publishing an accepted add free the slot. An admin can have up
to four outbound invitations open in one group at once, one per person
(E-74, `group_limit` in the status's `group_invitations`); a second
invitation to someone who has one open is refused until it is answered or
expires, and every open one counts toward the eight. The group's members
and its open invitations together stay within its 25 places (`member_limit`):
an offer beyond them is refused in plain words, and an acceptance whose add
would take the place of someone already in the group is answered `stale`
(E-74 review M1). Each accepted add cites the membership of the moment it
was offered, so adds accepted together are concurrent branches of the log
until the next membership change joins them. One admin's offers give at
most four such branches, and one more when that admin makes another
membership change while offers wait, so one admin stays under the eight a
group send can cite; two admins doing the same at once can reach ten, and
group sends then wait (`too_many_open_branches`) until a later membership
change joins the branches (see the [design](groups-2c-design.md#several-invitations-in-one-group-e-74-17-december-2026)). If a confirmation was lost, the admin can answer
a repeat acceptance from closed history while the offer is live and the
same signed add still admits that person. A block frees that contact's incoming slots and closes, as expired, the offers sent to them (E-74 review L3). The node
keeps eight closure records and evicts the earliest expiry first. These
records reserve no space for pending offers or groups. The node also saves one
number with the list: the highest expiry of any record that has been evicted
(owner decision D-38). A contact's unsolicited offer that expires at or below
that number is not admitted automatically, because it may be an old offer
returning after its record was dropped. It is refused without any write. The
node counts these D-38 refusals in memory (resets on restart) and reports one
number as `refused` in the status's `group_invitations` and
`group_network.invitations` objects: nothing about the sender, no rows. A
D-38 cutoff refusal is an expected silent refusal: it keeps the same wire
outcome, raises no rejection event and writes no diagnostic.
You can still import it with its invitation reference. A new offer with a longer lifetime
than the evicted ones passes. A new offer with a shorter lifetime can be
refused until its expiry is later than that number, and then you import it. When a restarted node
has an unset clock or a clock below its last saved time, it closes staged
offers and waits for the clock to recover before it starts new ones. A stale offer
means the original add no longer admits the recipient. The inviter must
start a fresh offer, and the recipient must consent again. The status lists
inbound, outbound, closed, unreadable and refused counts. Unreadable files are kept
for recovery. A public relay refuses group
invitations. After joining, set
the usual group routes for members outside the contact book.

If the recipient's invitation expires after the inviter publishes the add
and before the confirmation arrives, the group can show a member whose device
never joined. If the recipient's clock is behind, a full seven-day offer can
look longer than the allowed window. A shorter lifetime can help in that case.

## Group messages

These commands send and manage messages for group members. A pinned contact gets its copy over the personal path (step 3a). A member who is not a pinned contact (a group-only member) gets its copy only inside a forward-secret scoped session over a direct Protected Link (step 3b): it needs Protected Links and forward secrecy on this node, an owner route to that member for the group (`group route`), and a link the member has proved. Without forward secrecy the member is skipped when you send, with the reason `needs forward secrecy (scoped ratchet)` (`needs Protected Links (group-only exchange)` when Protected Links are off). A copy for a group-only member is never sent in the clear, through a relay or a mailbox, or as personal text. Blocking a group-only member ends its copies at once (the exception for blocked pinned contacts does not apply to it). A public relay refuses all of them.

**Missed messages.** Leave the network running. On startup or when a
member comes back into direct reach, the nodes check membership first, then
compare the messages they still have. An eligible member can supply another
author's signed message or proof of its retraction while the author
is offline. If a new message refers to one you missed, the node checks for
it even if another member just finished sharing their history. If the new
message came through a relay and no member is in direct reach, the check
waits for a direct connection. Read recovered messages with `group messages`
as usual. Recovery does not mark a live outbox copy delivered.

Both sides need catch-up support and a direct Protected Link. A relay or
mailbox cannot supply group history. Messages from before you joined are
withheld, and a message nobody eligible kept cannot be recovered. A round
checks up to three members, one at a time. A quick reconnect can wait until
ten minutes after the last successful check with that member, or an hour
after failed attempts. See the [catch-up limits](group-messages-spec.md#42-discovery-paging-and-send-allowance).

**If the author has left or was removed**, another eligible member must have
signed a direct reference to the item. Your node can receive that reference
later and then fetch the missing item automatically. A retracted message and
its retraction each need their own evidence. If a verified gap remains, the
node reports `group_msg_gap`. A last message that nobody else saw may be lost.

**After rejoining**, you can read while the node checks your old message
numbers. Keep another member in direct reach. The check runs for up to 45 seconds
from its first request and needs at least one answer, even an empty one.
It can finish early only when every member sent a request has answered.
A lost route, retries running out or a cooldown cannot excuse a missing
answer. Members never asked do not count. The running node must remember
its last committed number for this group since startup. No answer may
exceed it. The effective store number must match it, as must either the
outbox watermark or the saved forget note. After a restart, an unfinished check uses
the full window.
A send or retraction during the check waits for the saved result. Another
Android app gets the waiting message at once instead, because Android runs
every app request through one worker. If nobody
is reachable or the check gets no answer, try again when a member is in reach.
A completed check survives a restart. An unfinished one starts again when
members are reachable.

**Retraction** cancels further attempts to deliver the original message and
clears its saved outbox copy. It cannot recall a write already admitted.
The delivery history stays available. A blocked pinned contact who shares
the group gets empty answers to history requests. Your node can still learn
of a blocked admin's retraction from another member and hide the target.
Text received while its author is blocked stays hidden after unblocking.

| Command | What it does |
|---|---|
| `pathweft group --socket CONTROL send GROUP TEXT [--lifetime-ms N] [--hops N]` | Sign a message now, keep it, and queue a copy for each eligible member at this moment. Prints the message ID, the number of copies queued and the members skipped with a reason. The lifetime is 1 second to 7 days (default one day); hops are 1 to 8. A full outbox first removes its oldest records whose copies were all delivered (one `group_outbox_pruned` event each); if none can go, the send is refused, uses no message number, and the error names `outbox-forget`. |
| `pathweft group --socket CONTROL retract GROUP MESSAGE [--lifetime-ms N] [--hops N]` | Retract your own message (or any message, as an admin). The retraction is copied like a message. |
| `pathweft group --socket CONTROL messages GROUP` | List the messages this node holds, oldest first, in pages. Retracted and hidden text is never shown. |
| `pathweft group --socket CONTROL forget-text GROUP MESSAGE` | Erase this device's copy of the text and salt and stop retries. A hidden signed header prevents a late copy from restoring the text. This keeps the delivery record and sends no retraction. |
| `pathweft group --socket CONTROL forget-app CHANNEL` | For an app that is no longer installed: erase the stored text of all its groups and stop their waiting copies. Signed headers, retractions and your membership stay. Android does this when it reports an uninstall. Every group is tried: `unreadable` counts the saved files that could not be read, and after a failed save the command fails, so run it again. |
| `pathweft group --socket CONTROL outbox [GROUP]` | Show each record and, per member, the state (`queued`, `in_flight`, `unconfirmed`, `delivered`, `expired`, `cancelled`, `cancelled_removed`), the number of attempts, receipt queries and redeliveries, and the reason a copy is waiting, with a sentence that says what it is waiting for: `capability_unknown` (the peer has not shown it understands group messages; an older build never will), `no_route` (no owner route to a group-only member, set with `group route`), `no_proof` (the member has not proved the group on a live link to you yet), `no_hello`, `session_store_full`, `restart_pending` (approve or reject it with `pathweft sessions approve` or `reject` and `--group`), `scoped_unavailable`. Each row also shows its `path`: `contact` or `group_only`. |
| `pathweft group --socket CONTROL cancel GROUP MESSAGE` | End the copies of that record that were never written. Copies already written are left to finish. |
| `pathweft group --socket CONTROL outbox-forget GROUP MESSAGE` | Remove a finished record. A record with live copies is refused. |

Each group keeps at most 16 outbox records, the node at most 64, and one group's outbox file at most 1 MiB. When a send needs room, the node removes the oldest record whose copies were all delivered, and repeats until there is room. It never removes a record with a copy that expired, was cancelled, was cancelled by a removal, is unconfirmed or is still being sent; only `outbox-forget` removes those. Before each send the node first queues any earlier message of the group that was saved but not queued. It does this before it removes any record. If that needs room it removes finished records as a send would, and when none can go the error names `outbox-forget`. If it fails for another reason, the send is refused ("try again in a moment") and no record is removed. A send you are not allowed to make removes no record. At most eight copies per group are held sealed at once, and a copy to a peer that stays silent is sent again with a growing pause for about 21 hours. Unsent copies stop when a member is removed, their key is refused or the group is forgotten. A blocked contact still receives your group messages and sends a receipt for them; their ordinary messages to you stay blocked. A blocked contact's first message or restart that carries group traffic is accepted only while a group joins the two of you; otherwise it is dropped. When you forget a group the node keeps one number, the last message number you used there, so a later re-join does not reuse a number. If the group's message store cannot be read, the forget still goes ahead; the answer then says `message_number_note_skipped` and the node raises the event `group_message_number_note_skipped`, because that number was not kept.
