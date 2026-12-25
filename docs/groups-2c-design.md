# Group-only members and invitations

E-7 part 2c design, 5 December 2026. Part 2a stores and resolves signed membership events. Part 2b adds network delivery between pinned contacts and is in review. This design uses D-23 as the integration baseline. Group messages, their shared mailbox labels, and E-13 snapshots are later work. [Project decisions](../PROJECT_PLAN.md) · [Node membership](groups-node.md) · [Group messages](group-messages-spec.md)

## Member identity and authority

A node ID is derived from both public keys in an Identity v2 card. The encryption key opens a private packet. The signing key proves who signed a membership event. Recompute the ID from the exact pair in the signed create or add. Validate both keys using the existing Identity v2 rules. Check the event signature, its parent history and the author's admin authority. Run RESOLVE, the membership rules that settle conflicts, before using the result. An event waiting for parents, a rejected add or a name match grants no access. A forwarded event can have a different author and immediate sender. Check each independently. [Identity v2](identity-v2-spec.md) · [Membership spec §§3–4, 8](groups-membership-spec.md)

Derive a group-only peer entry from the current checked group state. Record the full public identity, introduction event and introducing admin for each group. Show “Introduced by [admin]” until the owner pins the exact identity through the existing card or verification-code flow. Pinning changes the local verified flag. It changes neither the membership log nor any app's contact grant. A contact label is a hint. A matching label with different keys is a different identity. A group-only peer cannot use personal text, app-channel text, personal mailbox labels or contact-level discovery privileges.

Apply D-23 at the group endpoint after packet authentication. The local node must have an accepted group. For events, require a current sender or a sender named by a checked introduction, subject to the local key and block gates. Keep the D-23 checked-introduction lane for events and the existing removal notification to the affected peer. A removed peer has no general catch-up or recurring session work for that group. Question 7 proposes a separate owner recovery path. For `GroupHave`, require both endpoints to be current and locally authorized. Check each event using its own signed history. Use an in-memory lookup before expensive work and repeat authorization under the commit lock. If a late event reverses an introduction, revoke its access, cancel work authorized only by it and surface the existing retroactive notice. Keep historical public keys for checking old signatures.

### Changed keys

Use the existing remove-old and add-new bundle with `replaces`, plus promote-new if needed. The log resolves the bundle with ordinary event rules. The replacement uses a new node ID. Stop sending to the old identity as soon as its removal applies, apart from its eligible removal notice. For the new identity, save `key_changed_pending` against the exact group, old ID, new ID and accepted add event. The Pathweft owner sees both fingerprints, who proposed the change, and a verification option. Owner approval or explicit verification of the exact new card unlocks it. Approval applies only while that add is still current. One group's approval grants no rights in another group or the contact book. The group's app can prompt the user to open Pathweft.

While pending, check signed events about the replacement that arrive through eligible peers. Hold network traffic with the replacement itself, including outbound hellos and group copies, until approval. Recheck the binding at queue, retry and commit time. On rejection, keep a local refusal for that introduction and return no automatic approval on retry or restart. Cancel stale work for superseded introductions. Never move the old session, routes, queued ciphertext or contact grants to the new ID. Use fresh session state when approved. A group stop or removal only cancels the authorization that depended on that group. A separate pinned contact or other live group can continue under its own rules. See question 4 for the proposed pending and block behavior. [Membership spec §8](groups-membership-spec.md) · [Contacts](contacts.md)

## Invitations

A pinned contact can receive an offer through the existing authenticated contact route. For a person outside the contact book, recommend an owner-started handoff. The admin imports the recipient's exact card for this invitation, and the recipient imports an invitation reference in Pathweft containing the inviter's identity, group and offer identifiers. Exchange these through a channel the two people already use, such as a QR scan in person. Show the existing verification code for comparison where they cannot compare cards in person. A route hint helps reach the inviter. It carries no authority. The owner flow uses the card for this offer alone. Apps with groups permission may initiate an offer only to a granted contact in a group they own.

The admin signs the offer and prepares the ordinary signed add. The admin keeps that signature private until publication. The offer carries the add's exact unsigned contents. The proof pages carry signed events that the proposed add depends on. The offer binds the group ID, exact recipient identity, inviter, offer ID, expiry and proposed add ID. The signed create binds the displayed group name and channel. Send the proof in bounded pages under the invitation scope. The receiver verifies the inviter's signature, the intended recipient, the signed create and the supporting history. The proof must establish that the sender is an authorized admin and that the add would admit this device. Until the proof checks, show only an owner-visible verification or delivery status. This is a bounded invite exchange and does not use normal `GroupHave` to admit an unknown group.

Before acceptance, keep only a private pending record and the bounded proof needed to verify it. A pinned, unblocked contact can start such a record with an authenticated offer. A non-contact needs the owner's imported reference before any remote packet can allocate one. Duplicate offers reuse the same record. Invalid, unsolicited or expired offers get no group file, session or route entry. The permission for a pending invite covers only the offer, its proof and its answer. Normal group events or summaries naming an unknown group cannot create a file. Explicit local create and owner ingest remain subject to the same file admission check. An owner import records intent and confers network access only if the imported history makes the owner a current member.

Pathweft shows the signed name and channel, inviter and verification status, the proposed member list as of the proof and the add being approved. The owning app can receive a limited invitation notice for its channel. It cannot fetch the pending proof or accept. Owner acceptance saves consent before replying, with the reply signed by the intended recipient over the exact offer and add. The admin rechecks its current authority and the add before saving and publishing it. The admin returns a signed publication confirmation under the same invite scope after the add is saved. The confirmation carries the signed add. The recipient checks that signature and compares the add ID and contents with the offer it accepted. This gives the invitee an authorized way to finish joining even though normal group intake for unknown groups is closed. The invitee creates ordinary group state after it has saved consent and checked that confirmation and the exact add. An acceptance retry can recover a lost confirmation while the offer is live. A duplicate decision never creates a second add. Then both sides use normal member catch-up. If the offered add no longer resolves, show that a new offer is needed. A different add requires fresh consent. Late events may still reverse an add and are reported in the usual way. A signed offer relayed by a third party is no stronger than its checked proof.

On decline, discard staged proof and close the offer. If an authorized add was already published, follow O11 and send a signed leave when the log permits. Keep only the bounded state needed to finish that leave. If the last-admin rule prevents it, show that cleanup requires another admin and keep local consent closed. On expiry, release pending storage and stop retries. An expired offer grants no consent even if ordinary log events arrive later. Closure and acceptance must survive a crash or a replay. Keep at most eight pending invitations. One pinned contact can hold one unsolicited incoming slot. Owner imports and invitations sent by the owner are exempt from the per-contact limit. The seven-day lifetime is the default and maximum. The owner may choose a shorter lifetime. [Membership spec §7 and O11](groups-membership-spec.md) · [App interface decision 7](app-interface.md)

## Sessions and routes

Reuse the existing pairwise sealing and Double Ratchet. Forward secrecy uses changing message keys so past messages are harder to read if a key is later stolen. Keep the current switch and first-flight, strict restart, receipt and reset rules. Report plain, first-flight, secure or strict-blocked as appropriate. Before a fresh reply contributes a key, the fallback first flight and subsequent unanswered sends have the existing long-term-key exposure. An outbound send must never drop to plain to bypass a strict restart decision.

Recommend a group scope for non-contact session state, with existing cryptography. Make the scope part of authenticated packet dispatch, session lookup and saved retry state. For a scoped first flight or plain control, prove possession of the signing key over the scope, exact sender and recipient and packet body. The outer box authenticates only the encryption key. A copied encryption key paired with a different signing key must confer no rights. Bind later ratchet traffic and its receipts to the established scope. Scope hellos, resets, acknowledgements and receipt queries too. A receipt must refer to a matching authorized delivery. Keep a single peer-wide share of the applicable queue and restart budgets across scopes. Do not create a scope from an incoming hello alone. Drop it when its authorization ends, and recheck authorization before spending a ratchet key or handing bytes to the network. Question 5 covers scope, framing and limits that still need review. [Identity v2](identity-v2-spec.md) · [Sessions](sessions.md)

Membership traffic keeps the part 2b direct-send rule. Use an eligible direct route if available. Keep a route to a group-only peer in the group scope and validate the destination identity when learning or using it. Discovery can find a path to an eligible member. A learned path never grants membership. Honest nodes send membership copies with zero remaining forwarding hops, without offline mailbox deposits. A receiver cannot prove a packet was direct from its remaining hop count. An authenticated, eligible batch that arrived through a relay still gets the same membership checks. If no direct route exists, report waiting for a route and rely on later authorized catch-up. Question 6 covers how direct paths are learned and verified.

The later group-message path retains the existing hop range of 1–8, default 8, and the decided shared deposit label per group and recipient. A public transit relay can forward encrypted traffic subject to its ordinary policy. It can see timing and size, and manual routes reveal endpoint IDs and the mutable hop count. Discovered routes use path labels. Similar copies sent together can reveal fan-out. A mailbox relay can correlate deposits under the same label and pickups under the same pickup key. Only members serve group history. [Node membership](groups-node.md) · [Group messages §10](group-messages-spec.md)

## Personal blocking and dedicated relays

Apply the existing local block list by exact node ID, even for group-only peers. In 2c send a blocked peer no invites, membership batches, summaries, retries, receipt answers or session controls. Recheck before writes, key advances and sends, including work queued before a block. A packet already handed off can still arrive. Signed membership events and admin actions received through an authorized, unblocked peer still resolve, even if their author is blocked locally. Blocking confers no authority to change the group for other members. Recommend prompting the owner about an existing block on an old identity before approving its replacement. An admin's claimed replacement must never silently edit the personal block list.

The future group-message rules are explicit. D-6 keeps the blocker's own group text visible to fellow members, including the blocked member. D-17 provides a transport receipt for valid group-message copies and keeps a text-free signed stub on the blocker's device, with no app delivery or wake. Personal receipts and session acknowledgements remain suppressed under D-21 and E-35. A shared group label stays in place. A person who wants to stop sharing future group content can leave or ask an admin to remove the member. Extending a no-send rule to future group text or its receipts requires an owner decision that changes D-6 or D-17. Question 4 records the boundary. [Contacts](contacts.md) · [Group messages §6](group-messages-spec.md)

On startup, `public_relay` must refuse personal group state, including pending invitations and unreadable group files. Report counts only. While running, refuse create, join, import, invite and key-confirmation paths before they write or do group work. Never run group intake, session setup or history workers there. Ordinary relaying of opaque packets continues. Mailbox pickup, feeds and strict-contact settings retain their D-21 treatment. A personal node can hold groups and can still relay under its usual settings. It cannot offer public relay mode while group state is present. [E-19](../PENDING.md) · [D-17 and D-21](../PROJECT_PLAN.md)

## Group files and abuse bounds

Recommend applying D-17's 16 active-and-pending group limit to admission of distinct group IDs on the node, with the eight-pending-invite sublimit. Count left, removed, archived and unreadable files until the owner frees them. Otherwise repeated joins or unreadable files bypass the disk bound. Do not evict live history to accept an offer. Have the owner explicitly export or forget retained history to make room. Pre-existing state above the cap remains readable and repairable while admission of new IDs is stopped. Serialize the check and reservation across create, invite staging, acceptance and owner import. Accepting a staged group reuses its slot. Reconcile interrupted reservations at startup. Question 3 covers inactive file handling and any additional byte ceiling.

Reuse the membership bounds. A group has at most 25 members. Each event cites a history capped at 1024 events and 255 per author, with the last 32 positions reserved for restrictive events. Hold at most 4096 events per group including the waiting buffer. The waiting limits are 64 events and 64 KiB per group, 16 per supplying peer and seven days. At the store bound evict the oldest rejected event first and report any gap. A copy claims an event ID only after its signature checks. E-13 keeps the version hint and addresses later compaction and removed-author flooding. It cannot restore missing evidence.

Use D-23's separate allowances of 64 event batches and 64 summaries per sender and group per hour. Keep 20 malformed copies per hour and the one-hour pause for that sender in that group. Keep the summary page cursor, the eight-tip bound, replies of up to 12 events in batches of up to three, and one reply per peer and group per 10 seconds. Near-full history catch-up can take about five to six hours with the accepted pacing. The 64-place owner outbox keeps 32 places free of membership copies, with four live group batches per peer across groups and a 24-hour lifetime. Finished copies are cleared automatically. Reuse direct retry of the original sealed packet when its wrapper is too large. Apply cheap size, identity, authorization and rate checks before disk work, and never create rate entries for arbitrary unknown groups or peers. Questions 2, 5 and 6 cover bounds for the new paths. [Membership spec §§1, 7, 10](groups-membership-spec.md) · [D-19 through D-23](../PROJECT_PLAN.md)

## Mutual admin removal after the queued copies are gone

If both admins remove each other while offline, each can believe the other is no longer a member. A normal summary from either side fails the current-member check. D-19's two-round seniority rule can resolve the duel only when a node has both signed events and their parents.

Recommend owner-directed recovery for v1. First check an eligible member who can still exchange history, or an owner-held export. If each admin still has their own removal in their log, export the signed events with their available ancestors and exchange them through the owner. Provide a narrowly scoped owner repair import for an existing group if ordinary ingest cannot use the counterpart as a sender. Run the same size, signature, authority, ancestry and RESOLVE checks. It must accept signed evidence regardless of the former peer's current network eligibility and must create neither a new group file nor network access for that peer. Inspect the conflict and winner in `group show`. Apply normal resolution and then allow network repair only as the resulting membership permits.

An automatic exchange limited to the two signed removal notices could be considered later. It needs a precise proof of the former peer's authority and a way to supply missing parents without opening history to removed members. Keep normal summaries current-member only. If no device or export holds an event or its required ancestry, an ID or digest cannot recover it. Report the missing evidence and the possibility of divergent local views. Where members cannot recover the history, owners can start a new group with a new signed create and agreed roster. Carry neither old message history nor admin rank into it automatically. Do not recreate a lost removal with a new signature or timestamp and call it the same event. Question 7 asks which repair path to ship. [D-19 and D-23](../PROJECT_PLAN.md) · [Membership spec §4](groups-membership-spec.md)

## Storage, interfaces and build order

1. **Built 5 December 2026.** Add group-file admission and public-relay checks before opening new network paths. Read existing version 1 membership files. Use a versioned private store for local admission, invite and key decisions, or a compatible migration with explicit older-reader handling. Preserve signed event bytes. Save private state atomically and update the in-memory authorization view from committed state. Rebuild on restart without replaying old notifications. See [Built in steps 1 and 2](#built-in-steps-1-and-2).
2. **Built 5 December 2026, on the desktop node and CLI only.** Add group-only identity lookup and approval state. Wire Pathweft owner screens and desktop owner controls to show the current identity, introducer and key changes. Add owner `group keys` and approve/reject operations that name the exact introduction. Keep app access scoped to the signed channel and the separate groups grant. Apps can see approved group state and pending-change notices only through that grant. No app approval operations. The Android owner screens and the app grant view are not built. No network traffic to a group-only peer exists yet. See [Built in steps 1 and 2](#built-in-steps-1-and-2).
3. Add group-scoped direct routes and plain sealed exchange, then group-scoped session controls. Keep the D-23 `GroupEvents` and `GroupHave` payload bodies and cursor. Add authenticated scope where needed. Test receive and retry authorization before enabling new peers. Keep old pinned-contact behavior compatible. Advertise support only once both sides can use the new path.
4. Add invite offer, proof-page and decision payloads. Keep them inside the encrypted envelope and separate from normal membership traffic. Specify signed fields, canonical encoding, deduplication and size accounting before implementation. Add owner `group invite` and `group invites` commands to initiate, inspect, accept or decline, using the desktop owner interface. On Android confirmations belong to Pathweft. Bind retries to the original offer and expiry. A recipient without support stays unpublished under the staged-add proposal.
5. Add the selected recovery flow and owner status. Extend `group show` and `group_network` with bounded counters or paged rows for pending or refused keys, invite state, no direct route, group capacity and unresolved gaps. App status should expose only state relevant to its grant and must avoid revealing a personal block. Verify the part 2b integration with D-23 before changing group-message fan-out. Include the new trust and recovery gates in the S-27 outside review.

## Built in steps 1 and 2

Steps 1 and 2 were built on 5 December 2026 for the desktop node and the `pathweft` CLI. Nothing here sends a packet to a group-only peer. The part 2b rule is unchanged: a node exchanges group events only with pinned, unblocked contacts. The Android owner screens, the app-facing grant view, sessions, routes and invitations (steps 3 to 5) are not built. The rules are in [Node membership](groups-node.md#group-file-limit-and-public-relays).

What was built:

- **Group-file limit.** Every group file counts, whether active, pending, left, removed or unreadable. The limit is the 16 groups of D-17 and nothing is deleted automatically. The check and the reservation of a new group ID are one step under one lock. Owner create and owner import both pass through it before any write. A reservation is given back on every path that does not save the file.
- **Over the limit.** A node that already keeps more than 16 files (for example from before the limit) still lists, shows, exports, writes to and imports into the groups it has. Only new group IDs are refused.
- **Public relay.** A `public_relay` node refuses to start if it has any group file or any saved group decision or reservation, and says how many (counts only). While it runs, every group request is refused before anything is read or written.
- **Private store.** A separate file, `<control>.groupstate.json`, holds the owner's key decisions and the marks of group IDs being admitted. A newer or unreadable store stops the node and is left untouched.
- **Group-only identity lookup.** The node derives, from each checked group log, the full identity, the introducing event and the introducing admin of every current member.
- **Replacement keys.** An add that names `replaces` shows as `pending` until the owner approves or rejects that exact introduction, or pins the exact new identity as a contact (shown as `verified`). `group keys` lists them. `group keys approve` and `group keys reject` take the group, the old ID, the new ID and the add event ID.

Where the build differs from, or settles, this design:

1. **Separate store, not a migration.** The design allowed either. Group files stay at version 1 with no change, so an older node still reads every group file this node wrote. An older node never opens the store, so it simply knows nothing of the decisions. A store with a version this node does not know stops the node from starting. It is not read as empty and not overwritten.
2. **The eight-pending-invitation sublimit is not enforced yet.** No invitation exists in steps 1 and 2. A reservation carries a kind (`create` or `ingest` today). The invitation step adds its own kind and the sublimit, with a store version bump.
3. **Decision bound.** The store holds at most 16,384 decisions (16 groups times the 1,024-event history cap) and is read with a bound of 6,298,112 bytes. Both come from existing numbers. No new limit was invented. The owner is asked to confirm this in the report.
4. **Pinning counts as verification, and a decision wins over it.** The design says approval or explicit verification of the exact new card unlocks the key. A pinned contact whose full identity equals the new identity shows `verified`. A stored approval or rejection overrides it, so a rejection stays until the owner approves. Neither changes network behaviour in this step.
5. **Approve and reject can replace an earlier decision about the same introduction.** This lets the owner change their mind on purpose. A different add event, even for the same old and new IDs, is a new introduction and is asked again.
6. **A blocked old or new identity is reported, never changed.** Key rows, `group show` and the decision result carry `old_blocked` and `new_blocked`. The node does not edit the block list, and a block does not stop a decision.
7. **Status counts every readable group.** The node loads each readable group's key state when it starts, on a background task, so `groups_checked` reaches the number of readable groups a moment after start (D-28 question 7). `group keys` and the status answer from this memory; a request reads a file only for a group that is not loaded yet.
8. **A rejected or pending replacement that is also a pinned contact still gets part 2b traffic.** Step 2 changes only what the owner sees. Holding traffic with a pending or rejected key belongs to step 3.
9. **A place is freed by `group forget GROUP`** (D-28 question 5, built in the review fixes below). It deletes the group file, the saved decisions and the reservation marks.

## Review fixes to steps 1 and 2

An independent review of the first build found no high-severity bug. The fixes of 5 December 2026, with the two owner decisions D-28 (5) and (7), are:

1. **Frame size.** `group keys` and `group show` rows gain `old_blocked` and `new_blocked` after the blocking thread finishes. The result now travels unpaged until those fields are added, and the pages are cut from the final rows. Before, a full page could pass the 32 KiB frame by about 41 bytes a row.
2. **Cost of a `group keys` page.** The node keeps each group's resolved key facts in memory (members, introductions, old identities). A request answers from memory and resolves nothing.
3. **Public relay and receipts.** A non-empty `<control>.group-receipts` file counts as group state and stops a relay from starting. A relay no longer opens, discards or reads group files when it starts.
4. **Failed saves.** A save that failed after its rename counts as saved, for group files and for the store; after a failed store write the store is read back.
5. **Unreadable group.** `group keys GROUP` returns the error. Without a group, the unreadable groups are counted in `skipped`. A named group is read under its lock.
6. **Restored add.** A decided add that a late event takes out and a later event brings back is reported once (`key_decision_restored`).
7. **Status.** The status holds no lock while it waits for the store: decisions are one snapshot, and the contacts guard is released first.
8. **File names.** Only lowercase 64-digit names are group files. The store refuses uppercase event IDs.
9. **Verified replacements.** A pinned exact identity gets no `key_changed_pending` notice.
10. **`group forget`** (D-28 question 5) and 11. **start-up load** (D-28 question 7), described above and in [Node membership](groups-node.md#group-file-limit-and-public-relays).

The new tests are listed in `work/e7-part2c-steps1-2-2026-12-05.json` under `review_fixes`.

## Test plan

- Extend the membership transcript cases for checked, waiting and rejected introductions, wrong-group events, key replacement, retroactive removal and mutual admin duels in both arrival orders. Repeat after save and restart. A forged event received first cannot claim an ID.
- Run node pairs with pinned and group-only peers. Try cross-group traffic, an unaccepted group, both public-key halves mismatched in turn, a reused encryption key with a different signing key, and an authorized group payload followed by personal text or an app send. Verify no unauthorized queue record, session advance or file.
- Exercise invitation import for a stranger and an ordinary contact offer. Test wrong recipient, invalid proof, no final page, offer replay, revoked admin, stale consent, separate signed channel, duplicate acceptance, decline, expiry and a crash between each durable step. Verify pending state cannot be used for normal catch-up. Race local create, import and acceptance at the cap, including retained and unreadable files. Test public-relay startup and every owner and network entry point at runtime.
- Test direct reachable, no route, and a deliberate relayed batch from an eligible peer. Inspect the honest outbound hop field. Check first-flight, established, strict restart, loss and duplicate receipt paths and measured packed sizes. Verify the reserves and pacing across groups, including a catch-up with more than eight tips and a restart between pages.
- Race block, removal and key approval against outbox commits, decrypt, session acknowledgements, receipt retries and route changes. Verify ordinary outbound work to the blocked peer stops, a valid event from an unblocked supplier still resolves, and unblocking does not resurrect cancelled work. When group messaging lands, test the existing stub and receipt rule separately.
- Expire both removal copies and recover from retained signed history with no network exception. Repeat with a missing ancestor and with both signed events absent everywhere. Verify honest gap reporting, no invented event, no current-member bypass and no extra group file.
- Use local node tests for these checks. Track device and real-route verification as separate evidence. The design has no implementation or test-run evidence.

## Owner questions

1. **Should an honest admin publish an add after signed acceptance, or publish it up front and rely on the invitee's local consent gate and a leave on decline?** Stage the signed add until acceptance and use an owner-imported reference to bootstrap non-contact offers. Confirm publication inside the same invite exchange. Keep the local consent gate even if an admin publishes an ordinary add outside this flow. A decline or expiry normally consumes no membership slot or event. The signed response ties consent to one add. Existing v1 membership events can still be published by an authorized admin, so a remote add alone cannot mean this device joined.
2. **What admission, proof size, pacing, replay and clock rules should govern invitations before a peer joins?** Reuse the pending-invite cap and lifetime, the group admission cap, the existing membership ancestry, batch and pacing bounds, and established invitation clock handling where applicable. Keep candidate proof in the reserved invite slot. Charge outbound pending offers to the pending-invite budget too. Scope replay handling to live offers and authenticated expiry. Approve any separate pre-accept storage, transfer, verification-work or replay-retention ceiling before implementation. A long legitimate proof must span pages. Unknown senders and arbitrary offer IDs must never acquire unbounded disk, retries or signature work. Unset clocks and restart must not silently reopen expired offers.
3. **Should the group-file cap cover left, removed, archived and unreadable files, and should it also enforce an aggregate byte ceiling?** Use the existing 16-group limit and eight-pending sublimit for all admitted group IDs. Count retained files until explicit owner cleanup, preserve over-cap existing state and reject new group IDs. Use the existing per-group store bounds for v1 and ask before adding a byte ceiling. Retained files still use disk and may hold the only repair evidence. Owner-controlled cleanup avoids both a counting loophole and silent loss.
4. **What can a pending replacement or blocked member exchange, and should blocking a group-only member carry to a claimed successor?** Hold all direct group exchange with a pending key. For 2c retain the no-send block on direct membership and session work, and still process valid signed events via eligible peers. Keep the separately decided future group-message and transport-receipt rules. Prompt about a blocked predecessor and let the owner decide whether to block the successor by ID. The node can keep the signed log consistent without silently trusting a successor or treating a claimed replacement as a block-list edit. Changing group-message delivery would change D-6 or D-17.
5. **How should sessions, authentication and resource accounting work for group-only peers?** Keep group-only ratchet state scoped to the group and peer, with a signed binding on bootstrap and authenticated controls. Share existing per-peer budgets across scopes and preserve the global queue reserves. Verify the existing storage and work bounds cover new scopes and ask before setting any separate session quota. One group's authorization should not unlock a second group or a personal channel. Scoped state makes removal and block cleanup local. Shared budgets keep a peer from multiplying retries or restarts through several groups.
6. **How should group-only peers find direct routes, and should invitations use transit relays or offline mailboxes?** Start with owner-provided or existing discovery-verified direct routes, scoped to the exact peer and group or offer. Keep invite proofs, membership events and summaries off relay mailboxes. Defer a protocol change for relayed invitation delivery until its admission and retry behavior is agreed. A route hint is not authority, and direct delivery preserves the documented part 2b routing behavior. People without a usable direct route may have to wait or use an owner-directed handoff.
7. **How should two admins recover after their mutual-removal copies expire or are lost?** Ship owner-directed repair from signed logs or exports first. Keep ordinary summaries current-member only. Report a gap if the proof is unavailable and let owners start a new group when the old history cannot be recovered. Retained proof lets the existing seniority rules settle the duel. Automatic contact with a removed admin creates a new admission path, and no recovery protocol can reconstruct missing signed evidence.

## One-step key replacement

The desktop owner command `pathweft group replace GROUP OLD NEW_CARD` signs the
remove and add, and signs a promotion when the old member was an admin. It saves
the complete change in one group-file write. The card the admin supplies also
approves that exact replacement on their node. The approval names the group,
the old and new identities, and the add event. The ordinary authority and
history checks apply to each event. See [desktop group membership](groups-node.md#replacement-keys).

## Step 3 wire and storage addendum

D-24 sets the authorization rules. D-30 approved the recommendations in this
addendum. Contacts keep using the existing part 2b formats. The new path
is only for direct group exchange between peers that both support it.

**Scope and signature.** Use the 32-byte group ID as the scope. Recommend a
versioned packet variant inside the existing encrypted envelope. In JSON, use
the existing lowercase hexadecimal encoding for the group ID. For signing,
recommend a fixed protocol tag and version, the raw group ID, the raw sender
and recipient node IDs, a packet-kind discriminator and the length and exact
bytes of the body. For a first flight the body includes the ratchet header
and ciphertext. Verify the signature with the key for the sender's exact
checked identity. The receiver also checks the encryption key and rejects
a membership body that names another group. Recommend binding later ratchet
packets to the same scope as authenticated data. This is information the
ratchet validates along with the ciphertext. Keep each hello, reset,
acknowledgement, receipt and receipt query in the matching scope.

**Session files.** Recommend indexing session records by peer ID and then by
scope within the peer's private state. Keep the peer-wide lock and account
for personal and group records under that lock. Keep existing versions 1–5
readable. Recommend session file version 6 when scoped records are present,
with explicit refusal by older readers. Store the scope with each queued
copy and saved receipt. Recommend outbox version 15 and group receipt
version 2 when scoped entries are present. Read existing files with their
original scope. The group event file and signed
membership events need no format change. Recheck persisted state against
current authorization before resuming work after restart. Remove a group's
session and route when the peer loses authorization in that group.

**Size.** The existing largest-batch test uses three 520-byte event copies.
Its first flight measures 2,247 bytes before ratchet encryption and 3,441
bytes in the outer encrypted box. The 4,096-byte ratchet plaintext bound
leaves 1,849 bytes over that batch. The 8,208-byte outer ciphertext bound
leaves 4,767 bytes over that box. A scope and signature outside the ratchet
ciphertext would leave its plaintext size unchanged. The group ID takes 64
hexadecimal characters and a 64-byte signature takes 86 unpadded base64url
characters, before field names and other framing. Measure the complete
packet in the chosen format against the existing 32 KiB direct frame bound
and check saved file sizes before enabling it. Keep direct retry of the
original sealed packet when a retry wrapper does not fit. No limits change
in this addendum. The [existing session file size test](sessions.md#size-of-the-file-measured)
leaves 337,955 bytes under the 2 MiB bound with four full sessions and
ten-digit skipped message numbers. Measure again with the chosen partition
and the existing replay and restart records filled.

**Decisions approved in D-30.**

1. Approve the packet variant, byte encoding for signatures and authenticated
   data, and capability exchange. Recommend a signed capability-only
   exchange for an already eligible group and exact peer on a verified
   direct route. Enable the new path for that peer after this exchange and
   allocate no session from an incoming capability or hello alone. Peers
   need a way to learn support before sending membership data, and old
   readers must keep working.
2. Approve peer-wide storage accounting when several scopes compete for the
   same limits. Recommend keeping the existing per-peer record and hello
   caps and the 2 MiB file bound, preserving the personal session and
   deferring a new scope when there is no room. Decide how replay and
   strict-restart markers share the bounds, and how scoped outbox and
   receipt files migrate and validate old records. Separate full-size files
   per scope would multiply the existing storage allowance.
3. Approve the owner route input and receive-side direct-route check.
   Recommend an explicit group-and-peer owner route and use of existing
   verified direct discovery where it can prove the peer. Require a direct
   link bound to the sender for the new scope. A remaining hop count of
   zero cannot establish how the packet arrived.

### Step 3 implementation checkpoint

The node checks a replacement's approval in the existing pinned-contact group
path. It checks when a copy is prepared, when a saved copy is retried, and when
group data arrives. A pending or rejected replacement is refused while that
exact add is current. At startup, the node reads the group files on a blocking
worker before serving traffic. The legacy receipt cache lacks a group ID.
The node withholds a cached reply when a readable group has a current pending
or rejected replacement for the peer. A receipt for a newly accepted copy
knows its group and is checked there.

The core can sign and open the new packet shape. The signature uses
`pathweft/group-scoped` followed by a zero byte, the one-byte version,
the raw group, sender and recipient IDs, the one-byte kind, a four-byte
big-endian body length, and the exact body. The version is 1. Kinds 0 through 7
are capability, hello, secure, reset, events, summary, receipt and receipt
query. The outer JSON encodes the body and signature as unpadded base64url.
For the ratchet, the first 32 bytes of authenticated data are the zero-padded
tag `pathweft/group-ratchet/v1`. The next three 32-byte fields are the group ID,
the first sender's node ID and the recipient's node ID. Each node ID is
derived from both public keys.

The largest-batch test with a maximum-length hello ID measured 2,247 bytes
of ratchet plaintext, 3,173 bytes in the signed body and 4,746 bytes of outer
ciphertext. With every ciphertext and nonce byte rendered as three JSON
digits, the frame was 19,338 bytes of 32,768. The measured shared session file
was 1,711,648 bytes of 2,097,152. It held four full ratchets, the existing hello
and replay budgets, and full restart markers. A full scoped receipt file held
1,024 rows and measured 134,244 bytes of 155,904.

Live scoped exchange remains disabled. Personal Protected Links are
anonymous. In the existing handshake only public relays prove their identity.
Public relays cannot keep group state. Discovery can prove a pinned endpoint
through a path, which can include relays. A direct path to a private member
still needs a way to prove who is on that connection before capabilities or
membership packets are accepted. The node rejects scoped packets on its
legacy receive path and leaves scoped outbox rows for the future direct path.

### Step 3 live path (built 5 December 2026)

This was the first desktop build of step 3. It added sealed membership
exchange. The [scoped session build](#live-scoped-ratchet-sessions) then added
end-to-end forward secrecy for eligible group-only traffic.

**Who is a group-only peer.** A current member of a group the node holds, who is
not a pinned contact. A pinned contact keeps the part 2b path, unchanged.

**Protected Links must be on.** With `protected_links` off there is no
group-only exchange at all. The owner route command is refused, scoped packets
are refused as a stranger's, and the node status says
`group_only_exchange.exchange = "protected_links_required"`.

**The link handshake (D-31).** A personal Protected Link stays anonymous. When
this node is about to send something for a group over its own link, it first
sends a *capability* over that link, and it does so again ahead of every packet
(see the review fixes below). A capability is a signed packet, sealed to
the peer's exact key, that proves who is on this end of this connection. It is
signed over a value unique to the connection (the hash of the link handshake,
which holds both one-time public keys), the group, the sender, the recipient and
the packet kind. The receiver checks it with the exact identity from its own
checked group log. Then it records, in memory and for that one link only, that
this peer proved this group. The record dies with the link, so every new link
proves itself again. A proof copied to another link, forwarded by someone else,
or signed by another key fails. A capability allocates nothing: it creates no
session and no file.

Each side proves itself on the link it dials. A link carries frames in one
direction in practice (the side that listens never writes on it), so two nodes
that talk both ways use two links and two proofs.

**The one gate.** `scoped_authorized(group, peer)` answers yes only when
Protected Links are on, the node is not a public relay, the peer is not blocked
or a pinned contact, the owner and the peer are both current members in the
checked log, and the owner's key decision allows the peer's current
introduction (so a pending or rejected replacement gets nothing). It runs when
a route is given, when a copy is queued, before each send and retry, when a
packet arrives, and in a sweep that runs after every change that can end a
scope (a log change, a key decision, a block, a forgotten group) and once a
minute and at start.

**Routes (D-30, 3).** The owner gives the address with
`pathweft group route GROUP PEER ADDRESS` (owner socket: `group_route`) and
removes it with `group route-clear`. The pair must already pass the gate. A route
is also the opt-in to receive (D-32): a node accepts a proof or any scoped packet
from a peer only for a group and peer it holds a route for, so both sides give
each other a route. Owner routes survive restart in a version 1 private file
(D-32 item 3). It holds up to 25 routes per group across 16 groups. The node
loads it on a background worker before starting traffic, then checks the saved
routes against the loaded groups. Cleanup removes routes when they lose
authorization. Forgetting a group also clears its routes. A public relay
refuses a non-empty route file and reports counts only. Exchange uses direct
connections and its own route table.
Existing discovery is not used: its proof is end to end and can pass through
relays, and `discovery_applies` is only for pinned contacts, so it cannot prove
who is on a direct link. The owner decided in D-32 not to use discovery for group-only routes for now.

**What travels.** Membership events, the `GroupHave` summary, receipts and
receipt queries, each as a group-scoped packet (`ScopedGroup`, version 1) with a
signature that covers the group, kinds and exact body. Frames of one link keep
their order, so the capability always arrives before the packets it covers. A
packet is accepted only on a link where the same peer proved the same group.
This is the link-bound freshness of review item 9: a stored copy replayed on
another link or on a later link that has not proved the group is dropped. A
stored copy that the node itself retries on a new link is accepted after that
link's fresh proof, and the receiver recognises the repeat by its envelope
ID. Any other payload from a group-only peer (text, app text, a mailbox label,
discovery) is refused and counted `not_group_scoped`. Group-only peers get no
personal text, app text, mailbox label or contact discovery rights.

**Queue and stored copies.** A group copy for a group-only peer is a normal
outbox row that names its group (outbox version 15). It shares the existing
rules: at most four live group copies per peer across all groups, the last 32
slots stay free, and a lifetime of 24 hours. A row with no route or no link
waits and says `group_link_unavailable` (its own failure reason, never
`recipient_not_pinned`). A row for a blocked peer is cancelled, as any other. A
row whose scope ended (removal, rejection, forgotten group) is cancelled and its
route and exchange state are dropped. A receipt confirms a scoped row only
inside the same group. Unblocking does not bring a cancelled row back.

**The four review items.** (7) Scoped rows get the blocked-contact cancel and
their own failure reason. (8) The session file expiry, retired-record pruning
and hello-key repair now cover nested scopes, each scope's version follows its
content, and an expired restart record or request names its group in the event
(`session_restart_expired`, `restart_request_expired` carry `group`). Hello keys
live inside one scope, so a personal first flight never uses a group key and a
group first flight never uses a personal one. (9) See "What travels".

**Size.** A capability frame is 2,164 bytes. A full plain batch of three
520-byte events is 12,696 bytes. The existing direct frame bound is 32,768 and
no limit changed. The secure first flight measurements of the checkpoint stand.

**Open at the plain exchange checkpoint.** Items 1 and 2 were built in the
[scoped session follow-up](#live-scoped-ratchet-sessions).
1. Scoped sessions: hello, secure and reset packets are refused
   (`scoped_session_unsupported`). The session store has the file format and
   the budgets, but nothing allocates a scoped session, so the D-31 (2) rule
   about a full session room has nothing to act on yet, and there is no
   forward secrecy with a group-only peer.
2. The scoped receipt query is only answered, not sent. A sent but unreceipted
   row is sent again as the same sealed packet.
3. Android and the app-facing grant view.
4. Using contact discovery to find routes (D-32). Route persistence is now built.

Tests: `node::tests::scoped_group` (real nodes over Protected Links), the
nested-scope tests in `sessions_tests.rs`, and the core capability test.

#### Review fixes and decision D-32 (5 December 2026)

An independent review of the live path found the link-proof design sound and
listed the issues below. The owner answered the open questions in D-32. All of
them are fixed on this branch.

**Bootstrap protection (D-32 item 1).** In the first live build a scoped packet
was sealed to the peer's exact key and signed,
and it travels under the Protected Link's fresh per-connection keys over direct
routes only. A stolen long-term key could still read old packets of this kind.
Only membership events, summaries and receipts could use that exchange.
The scoped session follow-up keeps the same content restrictions.

**Opt-in per peer.** Receiving needs an owner route for the exact group and
peer. Without one a proof or packet is dropped as `no_route`, and the status says
`no_routes`, not `enabled`.

**Proof offered with every packet.** Before, a node offered its proof once per
group on a link and never again. If the peer refused it (its group log was
behind, a key decision was open, a sweep ran), everything after it was dropped as
`unproven_link` until the link closed. A route moved to another member at the
same address never proved the new member either. Nothing on the wire says that a
proof was refused, so the cheapest safe choice is taken: a fresh capability goes
out ahead of every packet. The receiver acts on a proof only the first time (one
event, one count, one announcement); a repeat on the same link is ignored.

**Authenticate first.** The received counters and the `blocked` and `non_direct`
drop reasons now follow the authenticated sender, as on the contact path. A
forged source changes nothing. The check for a group-only sender looks at the
contact map under the read guard and copies nothing.

**Proofs end with the scope.** The node keeps a list of its live links that does not keep any link open (a weak reference is a pointer that lets the link close normally; it stops working once the link is gone).
When a member is removed, blocked, rejected as a replacement or the group is
forgotten, the sweep clears that member's proof on every live link. A
replacement key of the same member can then prove the group on a link that the
old key had held, and a second member who tries to take a group that another
member holds on a link is refused (`link_proof_conflict`).

**Receipt requests are paced.** A request for a receipt the node holds is
answered at most once per peer and group in each existing spacing between answers
(10 seconds), however many fresh envelope IDs the requests carry. Later requests
are dropped as `receipt_request_paced`. No new limit was added.

**Written or not.** One link lookup and one proof per send. A send that fails
before a byte can leave goes back to the queue with `group_link_unavailable`; one
that fails after the write began waits for a receipt as `unconfirmed`.

**Retry bound for group-scoped control rows (E-38, decided as D-48 on 14 December
2026).** A scoped membership row that the peer never receipts used to be chased
for its whole 24 hours, with only the recovery backoff (at most 30 seconds) between
rounds. A round is a ratcheted receipt request plus the saved packet sealed again,
two ratchet steps (`offer_capability` spends none), so a silent member took about
240 steps an hour and reached the 950-send limit of its session (`SessionFull`) in
about four hours. A scoped row now follows the schedule of group messages (step 3a,
`docs/group-messages-spec.md` section 13): at most ten rounds, spaced by the same
table, `RESEAL_PAUSES_MS` (5 s, 15 s, 45 s, 2 min, 5 min, 15 min, 45 min, 2 h, 6 h,
12 h). The first pause is covered by the 10-second receipt wait, so round 1 follows
it and the pause after round n is entry n; round 10 falls about 21 hours after the
first send. After round 10 the row is chased no more: no packet, no receipt request
and no worker wake-up (`Outbox::ready` and `wait_ms` skip it). A member who missed
the update gets it later by catch-up (group messages step 4, not built yet).

- **When a round is charged.** `Outbox::scoped_round` charges a round after the
  route and the link are known to work, with a fresh clock reading, and before the
  first ratchet step of the round. A round can still end without spending both steps
  (a plain fallback, or a sealing error after the charge); it counts all the same. A
  wait for a route or a link (`group_link_unavailable`) spends nothing and is not a
  round; it keeps the old backoff of at most 30 seconds, so a member who is offline
  for hours still gets all ten rounds when they return.
- **A first send that was sealed but never written.** If the link closes or the route
  moves after the first seal and before any byte leaves, the row goes back to the
  queue and the spent step is charged as a round
  (`Outbox::unwritten_after_scoped_seal`). A queued row that used up its rounds this
  way is not tried again (`ready`, `wait_ms`) and waits for catch-up, and each such
  retry waits the same pause as a recovery round. Such a row stays `queued`, so a late
  receipt cannot finish it (nothing was sent). Without forward secrecy the packet is
  the saved plain one and spends no step, but the failure is still charged; that only
  ends retries sooner. Found by the reviews of 14 December 2026.
- **Known limit: a failing disk.** If saving the scoped session fails after the file
  was replaced (the folder sync fails), the step is spent but the row is put back
  uncharged. This needs the disk to keep failing; the session's own limit of 950 sends
  still protects the peer. It is the same limit step 3a accepted for group messages.
- **Round 1 timing.** Round 1 normally follows the 10-second receipt wait. When the
  first write fails after a byte may have left, or after a restart of a row with no
  round yet, the row is due at once, so round 1 can come sooner. The total of ten
  rounds is unchanged.
- **Final state.** A row that used up its rounds in recovery stays `unconfirmed` (no new state or reason). A late
  receipt still finishes it (`confirm_scoped` takes `unconfirmed`), the group sweep
  removes it at its expiry as before, and until then it holds its place in the peer's
  four live copies. Finishing it as `expired` would remove that guard and make a late
  receipt useless.
- **Restart.** The count is the new `scoped_rounds` field of the outbox entry
  (`serde(default)`, written only once a round was counted), so the outbox file
  version stays 15 and an older file loads with no rounds. A restart keeps the pause
  of a row that had a round, so restarts cannot use up the rounds.
- **Pinned-contact group control copies (E-43 part 2, built; bounds approved as D-51 on
  15 December 2026).** Personal rows keep the old recovery. A pinned contact's group control
  copy (an unscoped `group_log` row) is resent as the saved packet in a `Redelivery` wrapper
  and its receipt request is minted once and then plain, so it spends no ratchet step per
  round. It keeps the recovery backoff (1, 2, 4, 8, 16 s, then 30 s) for the first hour after
  its first resend, then resends every 10 minutes until expiry: 262 resends over 24 hours
  instead of 2,884. The approved bounds are `CONTROL_RESEND_CAP_AFTER_MS` = 1 h and
  `CONTROL_RESEND_SLOW_MS` = 10 min (D-51). Authenticated activity from the contact on an
  existing link makes the waiting copy due at most once per `CONTROL_RESEND_SLOW_MS`; a new
  authenticated link or a usable direct route makes it due at once once, without resetting the
  slow spacing for the next try, so delivery when the contact returns is not delayed.
- **A copy that comes before the member holds the group (E-64, fixed 16 December 2026).**
  When a contact accepts an invitation, the admin saves the add and queues its copy for every
  member, the new one included, before it answers with the confirmation. The copy for the new
  member can arrive before that member has saved its join from the confirmation. That fits what
  three virtual phones showed for both new members (inferred from their outboxes and events, not
  traced on the phones). The member drops a batch for a group it does not hold
  (`unknown_group`), with no receipt. Over a forward-secret session it used to use up the
  message's key all the same, so the resends of that same sealed copy could never be read
  again, the receipt request was answered `known: false`, and the copy was resent until its
  expiry (on one phone 29 times in the 12.5 minutes watched). Now a direct batch for a group
  that is not held is dropped before the session is saved, as a refused replacement key
  already is: nothing is stored and nothing is answered, and the first resend that comes once
  the group is held is taken in and receipted, normally just after the 10-second receipt wait.
  Plain copies were never affected (each resend is read again), and nothing changes for the
  sender, its resend bounds, the scoped path, blocks or replacement keys. A copy kept unread
  this way costs the receiver one skipped message key when a later message of the session
  arrives, within the existing skip limits. If the receiver forgot the group while still a member, or declined after the add was published, the copy is still sent again until it expires, as before; each resend is now decrypted again and its key is kept as a skipped key (at most 8 days) instead of being used up on arrival. After the fix the receiver still answers one receipt request `known: false` per new member, because that request comes before the first resend; the symptom of E-64 is a `group_log` entry that is still unconfirmed after a minute. Tests: `node::tests::group_invite_receipt` (a new session, and one that already carried messages).
- **A copy that an hourly limit refuses (E-65, fixed 16 December 2026).** Found in the review
  of E-64. A member takes at most 64 event batches an hour from one sender for one group
  (counted in memory, and again in the group file), and a group file has a cap on senders with
  recent activity. Nothing of a batch refused by one of these (`rate_limit`) is kept, so the
  same batch is meant to be taken later, but over a forward-secret session the refusal used up
  its key the same way as in E-64. The copy was then resent until it expired, and up
  to four such copies fill the limit of waiting copies per contact, which stops the sender's
  other group copies to that member for up to a day. It needs more than 64 batches from one
  sender for one group within an hour (a long catch-up, or many membership changes, each of
  which goes out as a batch of its own), so it is rare. Now such a batch is dropped before
  the session is saved, as in E-64, and a resend that comes once the limit allows it is taken
  in and receipted. While the limit holds, each resend is decrypted again and refused again; in
  the first hour after its first resend a copy is resent every 30 seconds (E-43), up to about
  120 times, and up to four copies wait per contact, where before each resend was dropped at once
  as a duplicate. A resend that passes the allowance in memory but meets the file's count or the
  cap is charged to the allowance in memory. So after a restart of the member's node, whose
  allowance in memory starts empty while the file still counts the hour, the resends can fill that
  allowance and keep this sender's batches for this group out for up to about an hour longer than
  the file alone would; then they are read and confirmed. It is bounded and does not loop: once
  the allowance is full its refusals cost nothing, and other senders and groups have counts of
  their own. The cap on senders cannot bind in practice: it needs 256 rows of other senders with
  recent activity, and a node keeps at most 256 contacts. A batch from a sender the file ignores after
  malformed input (`contact_ignored`) still uses up its key: that refusal lasts and follows bad
  input from that sender. Tests: `node::tests::group_invite_receipt` (the member's allowance for
  the sender is used up when the copy arrives; it failed 3 times out of 3 without the fix) and
  `group_network_rate_limits_and_malformed_penalty` (the allowance in memory and the file's
  count both answer "later", an ignored sender does not).

**The ratchet steps one silent group-only member can cost on one scoped session**
(one session per peer and group; the limit is `MAX_SENDS_SINCE_RECEIVE` = 950):

| Source | Bound | Steps |
|---|---|---|
| Control row (`GroupEvents` or `GroupHave` copy) | 1 first seal + `MAX_RESEALS` (10) rounds x 2 | 21 |
| Control rows | `GROUP_LIVE_PER_PEER` (4) live rows for the peer, across all groups; an exhausted row keeps its place until expiry | 4 x 21 = 84 |
| Group message rows | `MAX_RECORDS_PER_GROUP` (16) x 12 (1 first seal, 1 ratcheted query, `MAX_RESEALS` reseals) | 192 |
| Both | | 276 |

276 is under 950, which leaves 674 steps for everything else on the session. Two
limits of this arithmetic. First, it holds for the 24-hour lifetime of the rows. A
member who stays silent for days can be offered new rows each day (at most 276 steps
a day on these figures), so the 950 limit is still reachable after several days of
total silence, the same open limit as for group messages in step 3a. Second, summary
announcements (`GroupHave` sent with `scoped_control`, no outbox row) also spend a
step each and are outside the figures above. Startup, a new link or route, a
Hello or a receipt can trigger one. Message catch-up also retries a readiness
request while waiting for membership evidence. A differing summary does not
reset the [readiness retry timers](group-messages-spec.md#as-built-step-4a).
Requests and acknowledgements each start at ten-second spacing and slow to
one every three minutes during a prolonged wait. E-43 bounds ratchet-sealed
summaries across new links and restarts.

#### E-43 part 1 (built 15 December 2026)

**Step 4a's credits do not bound `GroupHave`.** The four persisted catch-up send credits of the
[step 4 design](group-messages-spec.md#step-4-design-14-december-2026) count only the
`group_msg_have`, `group_msg_want` and `group_msg_sync` seals of message catch-up. Membership
summary announcements (`GroupHave` sent with `scoped_control`, no outbox row) are not catch-up
seals and spend no catch-up credit.

**Separate bound.** Each scoped ratchet record (one peer and group) has a persisted `GroupHave`
allowance between committed receives, built like the step 4a credits: an optional
`summary_spent` counter in the session file, omitted when zero (no file-version
bump), charged in the same save as the ratchet seal of a `GroupHave`, and reset only by the
next committed receive on that record. A new link, a new route or a restart does not reset it.
There are at most **4** ratchet-sealed `GroupHave` sends per record between committed receives;
a plain send that spends no ratchet step is not charged. After the allowance is spent, further
`GroupHave` announcements for that pair and group wait for a committed receive. They do
not fall back to plain transmission. The next receive wakes one fresh summary for
that pair. Outbox `GroupEvents` rows and step 4 catch-up keep their own allowances.

**Projected ratchet demand on one scoped session in 24 h.**

| | `GroupHave` bound | `GroupHave` | E-38 rows | Step 4a credits | Total | Against 950 |
|---|---|---:|---:|---:|---:|---|
| Without the proposal | 1 per 10 s for the pair, no saved budget | 8,640 | 276 | 4 | 8,920 | Projected demand under uninterrupted pacing, not a worst case: 9.4x the limit; the session cap stops sends at 950 (about 2 h 38 min from announcements alone) |
| With a separate 4-send allowance | 4 per session between committed receives | 4 | 276 | 4 | 284 | Estimate for one set of rows during silence with the allowance: 666 steps left |
| Shared with the step 4a credits | 4 shared | shares the 4 | 276 | 4 | 280 | Same basis, shared: 670 steps left |

The 8,640 is 24 hours at the one-per-10-seconds exchange interval; a restart clears that
in-memory pacing and can start another stream (and adds at least one immediate announcement).
The session cap stops sends at 950 (`SessionFull`). The estimate for one set of rows during
silence is 84 control + 192 group-message = 276 E-38 steps, plus the 4 step 4a credits and the
4 `GroupHave` sends with the allowance. A silent session gets at most 4 `GroupHave` steps over
its whole silence (the allowance does not reset per day); later row sets still share the 950
limit as before.

**Recommendations used for the integration build.**

1. Should `GroupHave` get its own 4-send allowance per scoped ratchet record, or share the 4
   step 4a catch-up credits? **Recommend its own 4-send allowance.** Announcements cannot use
   up catch-up credits (or the reverse), and the estimate is 284 of 950, leaving 666.
2. Should anything other than a committed receive reset it? **Recommend no.** Only a committed
   receive on that record resets it, as for the step 4a credits; resetting on new links or
   restarts would let a member forming links refill it and keep the cost unbounded.

**Removal notice (D-32 item 2).** A removed group-only member gets one removal
notice per group, only over a link this node already holds open to their route
after they proved the group to this node, and no catch-up after it. It opens no
new link, makes no outbox row and leaves no owed mark. Link proofs and the
temporary removal authorization live only in memory. A member who cannot be
reached this way misses the notice. Pinned contacts keep the owed mark of
D-23. The route and key of a removed member are kept for the one notice before
the sweep drops the route. Since E-70 (D-65) other members who are the removed member's contacts pass
the removal on; see [A removal reaches the removed person](#a-removal-reaches-the-removed-person-e-70-d-65).

**Tests.** `for_test` for a link binding is compiled only for tests and for the
`test-support` feature of the core, which only the node's tests turn on.


### Live scoped ratchet sessions

On desktop, the existing forward-secrecy switch enables group sessions. Both
nodes give an owner route for the exact group and peer. A scoped packet still
needs a capability proof on the direct Protected Link that carries it. An
incoming proof or Hello alone does not open a session. A membership exchange
can prompt the local node to offer a one-time Hello key for that group. The
first ratchet packet must use one of those keys. The ratchet validates the
group and both device identities along with its ciphertext.

Membership events, summaries, receipts and receipt queries move inside the
ratchet when it can be used. Plain sealed membership exchange still provides
the bootstrap before the session. Once a peer has sent valid ratchet traffic,
its plain membership traffic is refused. Hello and reset controls and their
acknowledgements still use signed scoped packets. A removal notice uses the
existing open link and can use the session before the node deletes its keys.

D-34 confirmed the existing desktop switch, route-clear behaviour, the end of
sealed bootstrap after the first valid ratchet packet, and fixed group ID
order for eviction. The same peer-wide lock and file cover all scopes.
A new ratchet waits when room runs out. Sealed membership traffic can still
use the bootstrap path before the first valid ratchet packet. Personal
operations can free group state in descending group ID order and report each
eviction. Rolling records such as Hello envelopes and restart history drop
their oldest group entries first. Personal entries keep their space. A restart request and its decision name the group and peer. The node
checks saved scopes against the current group log and block list. A saved scope
without a route stays idle. Adding a route again still requires a fresh link
proof after restart. See [session sizes and expiry](sessions.md#live-group-scoped-sessions).

## Step 4 wire, storage and limits addendum

D-36 approved the first invitation protocol. D-37 changed how the node sends the proposed add, closes offers and handles lifetime.

**Wire and handoff.** Use a versioned, signed packet family inside the
existing encrypted envelope. Give it its own signature tag and packet kinds.
Use fixed-width fields in signing order and the existing group event bytes.
An offer signs the group ID, inviter and recipient identities (both public
keys for each), a fresh offer ID, expiry and exact proposed add ID. Validate
both identities and the signed create, which supplies the group name and app
channel. For a stranger, propose a versioned Pathweft invitation-reference
string using URL-safe base64 without padding. It carries the inviter's exact
public identity, group and offer IDs, expiry and an optional direct route
hint. Show the text for copy or QR exchange in person. Import creates local
intent for that offer alone. The hint supplies reachability only. A pinned
contact can receive an offer over its authenticated direct contact path.

**Proof.** For a stranger, propose an invitation-specific Protected Link
proof over the connection binding, exact endpoints, group and offer ID.
Authenticate both peers. Only an owner import or the matching staged outbound
offer enables this proof. Send ordered pages of up to three signed events,
with a signed page index and final flag, under that offer. Bind each page to a digest of the signed offer. The pages contain the ancestry only. Ancestry is the earlier signed history the add cites. The offer contains the unsigned add. Reject incomplete
or inconsistent pages. Once complete, check the signatures, ancestry and
membership rules against the candidate proof and proposed add. Allow at most 64 requests per peer per hour and at least ten seconds between them. Apply that rule to offers, page requests and both decisions before opening the request. A peer must prove its identity before spending its allowance.
Pending data cannot serve normal catch-up, grant app access or start a member
session. Use direct links only, with no mailbox copies.

**Consent and publication.** Persist owner consent before sending a
recipient-signed acceptance of the exact offer and add. On receipt, the
admin again checks its authority and that the original add still admits
the recipient. Save that add before publishing it or signing a publication
confirmation for the same offer and add. The recipient checks the confirmation and the signature of the included add. It compares the add ID and contents against saved consent before creating normal group state.
Retries while live repeat the same signed decision or confirmation. After
a crash between add save and confirmation, recover by looking up the same add
ID. An add that no longer qualifies requires a fresh offer and consent.
Decline closes the offer and discards staged proof. With an already published
add, keep only the state needed to send a signed leave under O11. If the
last-admin rule prevents leaving, show that another admin must help.

**Reservation and expiry.** Propose a pending-invitation reservation in
group-state version 2. Read version 1 and preserve the existing group log
format. Serialize admission with create, owner import and acceptance. Count
at most eight pending offers, including outbound offers, inside the existing
16-group admission check. Use one private staging file per reservation, outside
the normal group log. Propose retaining only the proposed add and its ancestry,
up to the existing 1,024-event history bound, verified once when a complete
proof is present. The ancestry plus proposed add must fit within 1,024 events. The owner can shorten the default seven-day lifetime. Use a clock that advances
with running time and a persisted wall-clock floor. On restart with an unset
clock or a wall clock below the floor, expire pending offers, following the
mailbox invite rule. Decline, expiry and joining release the reservation. Blocking a contact
releases its incoming reservations. A separate closed list holds up to eight
records with group ID, offer ID and expiry. It evicts the earliest expiry
first. These records do not reserve admission space. They reject repeats
while retained. Once expiry has passed on the trusted clock, the normal expiry
check also rejects the offer. A live offer that has already been evicted has
no closed record to check, so the node saves one number with the list (D-38):
the highest expiry of any record that has left it. An unsolicited offer from a
contact that expires at or below that number is not admitted automatically,
and it causes no store write. The owner can still import it explicitly. A
new offer with a longer lifetime than the evicted ones passes. A new offer with
a shorter lifetime (D-37) can be refused until its expiry is later than the
cutoff, and then the owner imports it. Keep only the
private information needed to finish a declined offer or send a signed leave.
Two known clock effects remain. If the recipient's expiry passes after the
admin publishes the add and before the confirmation arrives, the group can
list a member whose device never joined. A recipient whose clock lags can
refuse a full seven-day offer; a shorter lifetime (D-37) is the remedy.

**Size.** Three maximum-size events total 1,560 bytes before wrapping. The
existing scoped membership measurement for three such events is 12,696 bytes
in a plain frame and 19,338 bytes in a secure first flight, against 32,768 bytes.
These are comparison measurements. The chosen invitation encoding needs its own
frame measurement. At 1,024 events the proof contributes at most 532,480 event
bytes. A compact JSON array of hex event strings takes at most 1,068,033 bytes,
including the array delimiters. This is below the existing 6,071,552-byte
group log file bound, before staging metadata. Eight such arrays take at most
8,544,264 bytes alongside retained group files. The per-invite proof ceiling
and aggregate footprint need approval, as do the exact encoding and worst-case
verification and replay costs. The final sizes depend on those choices.

### Desktop implementation

D-36 approved the preceding addendum on 6 December 2026. The desktop node
and CLI use `PGI1` for invitation references. The unpadded URL-safe base64
holds the inviter's two public keys, group ID, offer ID, a big-endian expiry
in milliseconds and a route tag. The route can be absent or carry a binary
IPv4 or IPv6 socket address. A route only helps the node reach the inviter.

The direct TCP exchange starts on a Protected Link, with a `PGI1 ` frame
prefix and a sealed invitation link proof. The peer replies with its own
proof before sending invitation data. The proofs sign the connection
binding so a recording from another connection cannot authenticate a peer.
Both the proof and the following packets name the exact group and offer.
For a stranger, the two endpoints must have the matching local invitation
intent. A pinned contact can first send an offer after proving its identity
on the link. With Protected Links turned off, pinned contacts exchange fresh
32-byte challenges on their usual direct connection and sign both challenges
with a separate signature tag. The invitation still travels inside a sealed
envelope. No invitation packet enters ordinary membership intake.

**Direct protected adapters (15 December 2026).** A discovered route is not
proof that the next device is the intended recipient. On anonymous adapter
links a `PGC1 ` DATA record carries an anonymous sealed box to the candidate
contact. Inside are the sender's node ID and an authenticated box containing
`pathweft/direct-contact/v1\0`, a request/answer byte (0/1), both node IDs
in sender-first order and the current 32-byte link binding. Both ends check
the saved contact key, block policy and exact binding. The check is local to
this link and does not change the handshake, contact list or group rights.

On a confirmed adapter, one `PGIA1 ` DATA record contains a request/answer
byte (0/1), a fresh 16-byte exchange UUID and a sequence of sealed envelopes,
each preceded by its two-byte big-endian length. Requests carry the link
proof and one request; replies carry the proof and zero to two response
envelopes. A response must match the waiting UUID, the exact live adapter
and the signed proof for that group and offer. A batch must fit one
32,768-byte record. Ordinary traffic can use the same duplex link while
the exchange waits. The signed invitation format and per-peer limits below
apply on both transports.

Invitation signing bytes are version, kind, group ID, sender public keys,
recipient public keys, offer ID and kind-specific body. The proof appends
the 32-byte link binding. Invitation packets use version 2. Offers sign an eight-byte expiry, a 32-byte
add ID and the exact unsigned add bytes. The add ID is derived from those bytes.
The offer signature protects the proposal during review. Fetch signs a two-byte page index. A page signs the 32-byte offer
digest, two-byte page index, one-byte final flag and up to three events, each
with a two-byte length. Decisions sign the offer digest and add ID. A publication confirmation appends the signed add bytes. A decline
can also include a signed leave for the offered add. The inviter can reply
that another admin must help if the last-admin rule prevents the leave.

The group-state file writes version 2 and reads version 1. The reservation
is saved before a private stage file is written. The reservation names one
group; a further outbound invitation of the same group names the group and
its offer (E-74, below). Startup clears a reservation whose stage file never reached disk.
The node saves a new clock floor with a successful reservation. It also saves
the floor when releasing an expired slot. A clockless restart clears staged
proof and releases its reservation. Normal group files keep version 1.
The staging format is version 2. The inviter keeps the proposed signed add
in the open stage until publication. Publication moves the stage to bounded
closed history without its proof or signed add, freeing the pending slot.
For a repeat acceptance, the node looks up the original signed add in the
membership log. It confirms only while the offer is live, the inviter is
still an admin and that exact add still admits the recipient. The node keeps
unreadable staging files for recovery and reports
their count. An unreadable open stage keeps its reservation, as an unreadable
group file keeps its group place.

#### Several invitations in one group (E-74, 17 December 2026)

Until E-74 a group had one open invitation at a time (D-36 step 4), so an
admin could not invite the next person until the first answered (the
owner's report of 17 December 2026). Now an admin can have up to four
outbound invitations open in one group (`MAX_GROUP_INVITATIONS`), each to
another person. An incoming invitation is still the only one of its group,
and every open invitation, either way, counts toward the eight pending
ones of the node.

**Keys.** The node keeps open stages by group and offer. A group's first
open invitation keeps the old layout: the group's `reservations` entry of
kind `pending_invitation` and the file `.group-invite-<group>.json`. Each
further outbound one is an entry `{group, offer}` of a new optional list
`more_invitations` in the group-state store, with the file
`.group-offer-<group>-<offer>.json`. The list is written only while it has
entries, and the store keeps version 2 (D-44, D-50): a node that never has
two open in one group writes exactly the files it wrote before, and an
older build refuses a store that holds the list, as it does for the other
optional fields. When the first one closes while further ones are open,
the next new invitation takes the free group entry; the further ones keep
theirs. A closed invitation keeps its file name by group and offer, as
before. On start-up each listed entry is read like the group's first: a
missing stage file releases its own entry, an unreadable one keeps its
entry and is counted, and a `.group-offer-` file the store does not list
is removed when it reads as a stage of that group (an unreadable one is
kept, as the old files are). The store refuses to load when an entry
repeats or a group has more than its four.

**Per offer.** Acceptance, decline, expiry, publication, a repeat
acceptance answered from closed history, deleting a contact and blocking
already named the exact offer; they now find their own stage and free
only its place. `group forget` closes every invitation the node sent for
the group, and so does leaving it (Android review L2; test
`leaving_a_group_closes_the_invitations_sent_for_it`). Blocking someone also closes, as expired, the offers sent to
them, as deleting the contact does: no exchange with a blocked peer can
complete one, and each would hold one of its group's four places and one
of the node's eight for up to seven days (review L3; test
`blocking_someone_closes_the_offers_sent_to_them`). `group show` lists
every open invitation of the group with the closed ones, and the status
counts each open one.

**Branches.** Each staged add cites the accepted membership tips of the
moment it was made. Adds accepted from offers that were open together
therefore become concurrent branches of the log: three offers made one
after another and accepted in any order give three adds that each cite
the create, and the next membership change cites all three. The resolver
takes these as ordinary concurrent adds by one admin. Two adds from this
node can only both be open branches if their offers were open at the same
time (an add staged after another was published cites it, while the group has at most eight), so this node's
own invitations open at most four branches, and one more when this admin
makes another membership change while offers wait, because that change
cites the membership before the adds are published: five per admin. A
group send cites at most eight open branches and defers above that
(GM-Q3, D-41; `too_many_open_branches`), so one admin always fits. Two
admins doing the same at once can reach ten; sends then wait on the nodes
that hold all the branches until a later membership change joins them (one
change joins at most eight tips). Without the limit of four the node's
eight pending invitations alone could fill all eight.

**Reported as a fork, not shown as a conflict (D-67).** These concurrent
adds are reported as `author_fork`: the resolver reports any events of one
author made at the same time, whatever they are, because in the spec that
is how an author who signs two versions of the log shows up (one report per
author, listing every such event). So several invitations open at once give
an `author_fork` for the admin once two of them are accepted. Here it is
harmless: every event of the fork is an add that the rules accepted and that
replaces nobody, and adds unite, so no invited person is left out by the fork
itself. An accepted add that found the group full or the person already in
does nothing; it has its own `member_cap` row, which still shows (E-74 M2
review L1). The report stays for good, also after a later change cites all
the branches, because the adds stay concurrent. The resolver, the spec and
the reports stay as they are. `group show` marks every row of such a fork
`accepted_adds_only: true` (`false` on the rows of any other author fork;
other kinds of conflict have no such field), and the Android app does not
count those rows as conflicts on the group's page (owner decision D-67).
Everything else still shows: a fork with a removal, a role change, a key
replacement or a leave in it, adds that a concurrent removal or demotion of
their author defeated (not accepted), and every other kind of conflict.
Because there is one report per author, a change the admin makes while an
invitation waits joins the fork (it cites the membership the waiting add
was staged from), and then the whole fork shows, for good, also for that
admin's later invitations, because the report is one per author over the
whole log (E-74 M2 review L2; judging each row on its own would need the
events' ancestry, a later option). Tests:
`groups::reports::tests` for the field, and the last test of
`node::invitations::several_tests` for three invitations accepted at once
(the fork, marked on every member's node) and for a promotion made while a
fourth waits (marked false).

**Duplicates.** One person has at most one open invitation in a group: a
second to the same person is refused (`this person already has an
outstanding invitation to the group`) until the first is accepted,
declined or expires, and then the person can be invited again with a new
offer.

**The member cap (review M1).** Concurrent adds are applied smallest event
ID first, and an add that finds 25 members does nothing (`member_cap`).
With 24 members and two offers made against the same membership, each fits
alone; if the second to be published had the smaller ID it would take the
last place, and the first person, already in the group, would be out on
every node. So publishing an accepted add is refused, and the acceptance
answered `stale`, when a member who was there before the add would be
missing after it: the first to join keeps the place. And an offer is
refused when the group's members and its open offers would fill its 25
places (`the group's members and open invitations already fill its 25
places; …`; the status reports `member_limit`). Offers of another admin
are not counted there; the publication check covers adds already in this
node's log, while two disconnected admins publishing for the last place can
still displace one member when their logs sync (a pre-existing cap limit). Tests:
`near_the_member_cap_a_later_acceptance_cannot_push_out_someone_who_joined`
(both orders of the IDs) and `members_and_open_offers_never_exceed_the_member_cap`.

**Tests.** `node::invitations::several_tests`: three offers accepted at
the same moment (three branches, everyone a member, a repeat accept
answered per offer, a promotion that joins the branches, messages before
and after it reach everyone); four that end one by one in another order
(accepted, declined, accepted, expired), with the per-person refusal and
the group's limit; the node's eight across two groups and `group forget`;
a restart with three open (a further reservation without a stage, a stray
file, an unreadable further stage); and an offer saved in the old layout
that still completes beside a new one. `groups::tests_admission` checks
the store entries, their release and their limits.

The three-event page test measured a 1,601-byte signed body. One sealed
envelope took 9,974 bytes before record framing. The size varies because
the JSON envelope writes each ciphertext byte as a number. The test's upper
bound is 11,138 bytes when every byte uses three digits. A Protected Link
adds 19 bytes, for at most 11,157 bytes on the wire. The inner frame limit
is 32,768 bytes.
The full-stage size test uses 1,023 maximum-size ancestry event byte strings. The unsigned add fits in the offer body and occupies the last event position in the proof bound.

A skipped removal notice with a sealed packet and a live link can retry
once on the next one-minute tick. The retry uses the same open connection,
the proof recorded in this run and the original sealed packet. It does not
dial a peer, start a session or create an outbox row. The saved group route
and session can therefore be removed after the initial attempt. Unused removal routes and keys are discarded when that publication finishes. It discards a retry if the peer was blocked or
re-added, or if the original open connection is unavailable. The retry queue
starts empty after a restart.

## Step 5 recovery and status addendum

**Status (7 December 2026): built for the desktop node and CLI.** Owner repair
import, owner status and the app group status (owner decision D-39) are in the
desktop node. The Android provider and the Kotlin app interface are not built
and not tested. The built behaviour is described in [Desktop group
membership](groups-node.md#recovery-and-status-step-5) and, for apps, in [Interface for
other apps](app-interface.md#group-status-for-apps-d-39). The notes below are the
design they follow.

### Owner repair import

Use `pathweft group repair-import GROUP HEX [HEX …]` on the desktop
owner socket. Copy the signed hexadecimal event strings from `group export`.
Supply missing parents first when available. Skip the signed create, which
the receiving node already holds.

`group ingest` asks for a pinned, unblocked contact and can start a group
from a signed create. Repair import takes no contact argument. Under the
group's write lock, require a readable local log with an accepted create
for that group. A pending invitation alone is insufficient. The owner may
repair a retained log after leaving or being removed. A public relay refuses
the command.

Reuse the owner socket frame, one-to-three-event batches, 520-byte event
size and normal log intake. Charge batches, malformed copies and waiting
copies to the local owner identity under the existing per-supplier bounds.
Check each copy's signature, authority and signed parents as usual. Run
RESOLVE, the membership rules that settle competing events. Refuse oversized
input and report a verdict for each submitted copy, including wrong-group
and bad-signature verdicts. A copy that needs missing parents stays in the
existing waiting list and claims no event ID until it checks. Report the
waiting count and the count of distinct missing event IDs after the batch.
`group show` lists those IDs using its existing report pages. Save the
original signed bytes in the existing file with no new admission slot.

Run the usual cleanup for members who lose access. The import creates no
route, session, receipt, owed publication or catch-up for a removed peer.
Any later exchange must pass the usual membership, key and route checks.
Ordinary summaries still require two current members. If both removals
are present, `group show` marks the senior event and shows which events
the rules accepted. Seniority uses the signed history each admin cited (D-19).

A retained event can point to a missing parent. If both removals are absent
and nothing cites them, a zero gap count means there are no known missing
IDs. It cannot establish that the history is complete. When reviewing the
duel, say that the local log and supplied evidence do not show it. If the
owners exhaust their copies and still lack the evidence, they can start a
new group. A fresh signature or timestamp cannot replace a lost event.

### Owner status

Use `group show` for one group's pending and refused replacement keys,
invitation phases, and current members missing a direct route. Count
route availability using the existing contact or scoped route checks.
Count peers eligible for direct membership exchange and exclude the local
device. Use the existing member rows and page any added report rows with
the current owner socket page builder after adding all fields.

Both `group show` and the `group_network` section of desktop node status
show group places used out of 16, pending invitations out of 8, and the
closed invitation count out of 8. Count each group ID once, including
reservations and retained unreadable files. Closed invitations use neither
a group place nor a pending slot. Show actual use if old files exceed the
cap. Reuse the invitation store and its inbound, outbound, closed and
unreadable counts. Aggregate key, missing-route and gap counts in
`group_network`. Distinguish waiting copies from distinct missing event IDs
within each group. Derive counters from checked logs and current state and
report how many readable groups they cover. Keep the existing page, log,
waiting and invitation bounds.

### App status (D-39, decided and built on the desktop)

D-6 and app-interface decision 7 permit approved group state within an
explicit groups grant and the app's own signed channel. The owner decided
(D-39) on an owner-set grant, off by default, and a read-only paged
`group_status` request that needs it. A reply row holds the group ID, the
signed name, whether the owner is a member, and whether an exact key change
needs the owner's approval. It is read from checked membership and exact key
decisions, so a personal block cannot change it through route loss or
invitation cleanup. Invitation notices stay on the invitation interface. The
repair, route and capacity details stay on the owner socket. The owner decides
invitations and key changes in Pathweft.

### Part 2b integration check

Before group-message fan-out work, run the D-23 desktop membership checks.
Cover catch-up after restart and the separate event and summary allowances.
Check that saved owed events retry and clear when queued, including the
existing removal notice to a pinned contact. Check that receipts close only
the intended copies, that saved receipts work after a restart, and that
an oversized redelivery wrapper retries the original sealed batch. Exercise
the summary cursor with more than eight tips and with a batch of duplicates.
Check that it advances, wraps once and resets on a new session (D-26).
Also check that repair alone starts no exchange, including after restart.

**Where the checks live.** Group-level repair tests are in
`crates/pathweft-node/src/groups/tests_repair.rs`. The node-level repair and
status tests are in `src/node/tests/group_repair.rs` and `group_status.rs`. The
D-23 checks are the existing group-network tests (catch-up after restart,
separate event and summary allowances, saved owed events including the removal
notice, saved receipts, the oversized redelivery wrapper and the summary
cursor), plus two added for step 5: a receipt closes only the copy it names,
and the summary cursor starts again on a new session.

## A removal reaches the removed person (E-70, D-65)

Decided by the owner on 17 December 2026 (D-65, which changes D-32 and D-33). Built for the node
(desktop and Android) on `t3/e70-relay-removal-notice`. E-76 adds a local outbox flag. The wire format is unchanged.

**The gap.** When an admin removed a member R who was not the admin's contact, R was never told
on a phone. The admin's node sends its one notice to such a member only over an owner route
(D-32, D-33), which the app never sets. The admin's outbox copy goes only to pinned contacts.
Other members dropped R's summaries because R was no longer a member. So R's phone kept showing
R in the group, and what R wrote there reached nobody: every member holds it back until a
witness exists (`needs_witness`).

**Passing it on.** A member B passes on a signed `remove(R)` once, when all of these hold:

- B's network intake (an event batch from any member, including catch-up answers) newly accepts
  the removal, R was a member before that intake, and R is not a member afterwards. So of two
  concurrent removals of R that arrive in two batches, only the first is passed on.
- B itself is still a member, and R is B's pinned contact.
- If R sent the batch, it did not include this removal. A batch from R can supply just the
  missing parent of a removal B already held. In that case B still owes R the removal.

B then saves a D-23 owed mark for R and that one event, in the same write as the log. The
owed-copy worker queues it as an ordinary `group_log` copy, with the usual outbox limits: four
live copies per peer, 32 places kept free, 24 hours, and the E-43/D-51 resend schedule. Then it
clears the mark. An intake that owes such a copy wakes the worker at once; it does not wait for
the one-minute tick. Because the mark is saved with the log, B passes each removal on once, also
across a restart. A mark that could not be cleared costs at most one repeated copy, as for D-23.
Only the removal itself travels. Later events and the rest of a key-change bundle never do.

**A mark that no longer holds is dropped.** Before the worker sends a pass-on mark (R blocked, no
room in the outbox, or a restart can keep it waiting), B checks again that the removal is still
accepted and that R is still not a member, as the admin's own notice does before a retry. If R
was added again, or the removal lost a conflict that arrived later, B drops the mark and sends
nothing. On its own, the removal would make R count itself out of a group that every member
still counts R in, until R hears of its return (D-81).

**While the copy waits (E-76).** The worker queues an owed removal separately so cancelling it
preserves unrelated events. A local `removal_notice` flag stays on the outbox entry across restarts
and re-encryption. The worker rechecks the removal after queueing and uses the returned
envelope ID to cancel it if stale. On membership changes, at startup and on the periodic sweep,
B opens flagged copies
and cancels each by its current envelope ID if R is back or that exact removal is no longer
accepted. B checks again before a send attempt. This cannot recall a write already underway: a
copy sent before the change still applies, and R then recovers as in known limit 6. Entries from
older versions have no flag and keep their original behaviour until they expire. An older build
refuses an outbox that holds a flagged copy until that copy has left it (a desktop downgrade within
about a day of queueing one; Android cannot downgrade through Play). A removal can still be passed
back to R when R sent it in one batch and its parent in a later one; R then holds a harmless
duplicate.

**What R needs to check it.** R takes the copy like any batch from someone it still counts as a
member. It finds the admin's identity in the log, checks the signature, and runs RESOLVE to check
the admin's authority. Then it applies the removal. If the removal cites an event R does not
hold, the removal waits for that parent, and R asks the usual way: it sends its summary. A
current member that holds an accepted removal of R answers a summary from R, a pinned contact
who is no longer a member (the group log itself checks that R is pinned, besides the node's own
checks on who may send). It answers only from that removal and the events it cites, directly
or through other events, in pages of 12, under the existing pacing: one answer per 10 seconds and
64 summaries an hour. It never sends its own summary back and never treats R's summary as equal,
because its own tips can name events written after the removal. The in-memory filter lets such
a summary through only when this node is a member and R has an accepted removal. Everything in a
removal's ancestry was written before it, while R was a member or before R joined, and a member
can read the whole log. So R learns nothing it could not have known as a member.

**After it.** R no longer counts itself a member. Its own chat and the owner's `group send`
refuse a new message (`not_a_member`). Copies of what R wrote before it knew stop, because R no
longer counts as a member. R does not initiate an exchange. A node announces a group only while it counts
itself and the peer as members. While members count R out they send it no announcement,
group message or message catch-up.

**Not abusable.** A mark is made only for an accepted removal: its signature checked, its author
an admin in what it cites, and nothing accepted attacks it. The mark is only for the member it
removes, and only at a member who pins that person. A removal R already holds changes nothing
at R (a duplicate). Marks keep the D-23 bounds (12 events per peer, 256 peers), and copies keep
the outbox's group limits. A blocked contact still gets a mark, but no copy while blocked: the
owed retry and `queue_group` skip blocked contacts. Its summaries are dropped before any group
work (`blocked`). After an unblock, the mark goes out at the next retry. A copy queued before a
block is cancelled by the block and is not passed on again. R then learns of the removal when it
next asks. A removed member's summaries count against the existing summary allowance.

**Who tells R.** Each member who pins R does, once, if R also pins that member; R keeps the first
copy and the others are duplicates. The admin's own phone tells R only if R is the admin's
contact, as before. A member who is not R's contact passes nothing on. If no member is R's
contact, R gets only the D-32/D-33 notice, which needs an owner route that the app never sets,
so on a phone R is still not told.

**Known limits.**

1. A removal that a member's own change accepts (`group remove`), or that arrives by an owner
   ingest, a repair import or an invitation's proof, is not passed on by this rule. The author's
   own publication covers the first case, and R can still ask.
2. A member who stops being a member through a late event other than a `remove`, for example
   when the add that admitted them is rejected, is not told this way.
3. R may hold events the answering member lacks, for example R's own concurrent removal of the
   admin. Then R can resolve the log differently, and the answer still holds only the removal's
   ancestry. R may count itself a member until that duel is settled the usual way.
4. R learns of the removal only when a member who pins R has the removal and meets R. The
   outbox copy lives 24 hours. After that, R learns when it next asks: a phone announces its
   groups to a contact each time their link is confirmed, and a forward-secrecy session does so
   when it starts.
5. A node counts as removed while the log holds any accepted removal of it and it is no member.
   So a node that was removed, added again and then left still has its summaries answered, with
   the history up to its old removal. It held all of that already, and its summaries count
   against the usual allowance, so this is allowed (E-70 review L2).
6. [D-81](groups-removal-return-design.md) covers a re-add or a removal that loses a conflict.
   Only a network batch that restores R triggers an immediate announcement to pinned R.
   A return through `Ingest` or a member’s own write that wins a conflict waits for the next link confirmation.
   After a restart the next link confirmation also works. R answers only a pinned, unblocked
   contact it still counts as a member, if its latest accepted exit was a removal. The usual
   signature and resolution checks decide whether R is back. A lagging member may learn the
   removal from R instead. R still needs the retained group and a direct link to a member
   contact who counts it back in. With no such contact, group-only routes cannot deliver a return.
7. A removed member, or one who left, who still keeps the group cannot be invited again: the
   incoming offer is refused before acceptance (`invitation group admission changed`), and a join
   would refuse the existing file. Forgetting the group first works. E-83:
   [design approved (D-82), to build after D-81](groups-reinvite-design.md).

Tests include `queued_removal_is_cancelled_after_readmission`,
`queued_removal_is_cancelled_after_rejection` and
`group_a_parent_from_the_removed_member_completes_a_removal_owed_back`.
Other tests: `node::tests::group_removal_notice` (three nodes as on phones: B passes the removal on and
C sees it; C, missing a parent, gets the history up to its removal and nothing after; a blocked
contact gets nothing while blocked, B keeps the mark, and C gets it after the unblock; a mark
still owed at a restart goes out after it; a removal is passed on once and repeats change
nothing), the groups tests `group_a_removal_is_owed_to_the_removed_contact_and_answered_only_up_to_it`
(also: a removed node that is no pinned contact gets no answer),
`group_a_removal_owed_to_a_member_added_again_is_dropped`,
`group_a_removal_owed_that_loses_a_conflict_is_dropped`,
`group_a_second_concurrent_removal_owes_nothing_more` and
`group_a_removal_from_the_removed_member_itself_is_not_owed_back`, and
`group_network_removed_member_gets_only_its_removal_from_a_summary`.
