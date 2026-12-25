# Private group membership log — specification

**What this is.** The technical spec of how a private group keeps its member list: signed events, who may do what, and what happens when admins act at once. Plain-language decisions: [groups.md](groups.md).

**Status, 4 December 2026. Decided design, not built. Not reviewed by a second agent.** Section 12 records the version 1 decisions. D-17 adds the signed app channel in §1 and the version hint in §7. The E-13 section covers later versions. This specification uses [Identity v2](identity-v2-spec.md) to sign membership events and [pairwise Secure transport](forward-secrecy-spec.md) to carry them between members. Group messages are defined in the [group-messages spec](group-messages-spec.md).

**What was and was not checked.** A throwaway Python model of sections 3 to 5 (no encodings, no signatures, not committed) was run on the worked examples and on about 7,500 random concurrent histories; results are quoted where used. **Not verified:** every byte encoding, signatures, the transport, the limits' arithmetic against the outbox and mailbox, and the whole of sections 7 to 9 (design only). Research claims come from fetch-tool *summaries*, not verbatim text, and say so in the references.

**The rule in one paragraph.** The membership of a group is the result of a pure function over the *set* of signed events each member holds; arrival order never matters. Each event names the events its author had seen (a hash DAG). An event counts only if its author was an admin in what that author had seen. On top of that, a **removal wins over anything the removed person did concurrently**: if admin A removes B (or demotes B), every admin-only event by B that A had not seen is thrown out, together with everything built on it. Where two admins act against each other at the same moment, the admin who has held the role longer wins; when a cycle of three or more makes that impossible, all the contested removals are thrown out. A last-admin guard in the final replay means no resolved state ever has zero admins.

## 1. Events and exact encoding

All integers are big-endian; all fields are fixed-width except the three explicit lengths. `||` is concatenation. A *node ID* is the 32-byte ID of identity v2 (`SHA-256("pathweft/node-id/v2\0" || 64-byte public identity)`); a *public identity* is 64 bytes. Members are identified by node ID.

```
M = version (u8 = 0x01) || type (u8) || group_id (32) || author (32) || n_parents (u8) || parents (32 x n_parents) || body
wire = M || signature (64)
signature = Identity::sign(b"pathweft/group-event/v1", M)         (signs domain || 0x00 || M, Ed25519 as in identity v2)
event_id  = SHA-256(b"pathweft/group-event-id/v1" || 0x00 || M)   (the id covers M only, not the signature)
```

| type | code | body | notes |
|---|---|---|---|
| create | 0x01 | `name_len (u8, 1..48)` `name` `channel_len (u8, 1..64)` `channel` `creator_identity (64)` `nonce (16, random)` | `n_parents = 0`; the `group_id` field is 32 zero bytes; `author` = node ID of `creator_identity`. **`group_id` of the group = `event_id` of its create event.** `channel` is the creating app's `AppChannel` (a dot-separated ASCII name of at most 64 bytes, as in [app-interface](app-interface.md)); it is signed, so every member agrees which app owns the group (group-messages spec OQ-2). Decided by the owner on 4 December 2026 (D-17). It sits between `name` and `creator_identity`. |
| add | 0x02 | `identity (64)` `replaces (32)` `label_len (u8, 0..32)` `label` | introduces a member with both public keys (decision 3). `replaces` is 32 zero bytes, or the node ID of a former member whose key this one replaces (section 8). |
| remove | 0x03 | `target (32)` | node ID of a current member other than the author. |
| promote | 0x04 | `target (32)` | member to admin. |
| demote | 0x05 | `target (32)` | admin to member; the target may be the author (stepping down). |
| leave | 0x06 | empty | the author leaves. |

Decoding is strict: wrong version or unknown type, wrong length, trailing bytes, `n_parents` over 8 (or 0 for a non-create, or non-zero for create), parents not strictly ascending bytewise (so duplicates are impossible), a `name` outside printable ASCII `0x20..0x7E` or with a leading, trailing or doubled space, a `label` outside `[A-Za-z0-9_-]`, a `create` `channel` that is not a valid `AppChannel` (1 to 64 ASCII bytes, dot-separated), a public identity that fails identity v2 validity (both halves non-zero; the Ed25519 half passes `crypto_core_ed25519_is_valid_point`, so it is a canonical curve point in the prime-order subgroup and not of small order) are all **malformed** and dropped. *(Clarified 4 December 2026, D-20: identity v2 names that function, which also refuses points outside the prime-order subgroup; the earlier words here said only "non-small-order".)* ASCII-only is deliberate (owner decision O8, 1 Dec 2026). A group has no rename event; an app keeps its own display name.

**Honest authors choose parents** as the tips (accepted events with no accepted child) of their own resolved view; with more than 8 tips they take the 8 smallest ids. Parents are never rejected events.

**Limits.** `MAX_MEMBERS = 25`, `MAX_PARENTS = 8`, `MAX_EVENT_WIRE = 520` bytes (the largest is an `add` with 8 parents and a 32-byte label: 516), `MAX_EVENTS = 1024` per group (about 520 KiB). **The caps are validity rules judged from an event's own past, so every member computes them identically:** an event is not locally ok if `|anc(e)| + 1 > 1024`; if the author already has 255 events in `anc(e)`; or if `|anc(e)| >= 992` and the type is not remove, demote or leave (the last 32 positions are reserved so an abusive admin can still be removed). A log at the cap cannot grow; there is no compaction in version 1 (O7). Separately, a node stores at most 4096 structurally valid events per group (accepted, rejected and buffered together) as a disk bound; this storage bound depends on arrival order and is the one non-convergent case, see section 10.

## 2. Hash DAG or per-author chain (recommendation: DAG)

| | Hash DAG (this spec) | Per-author chain with sequence numbers |
|---|---|---|
| Causal knowledge needed for strong removal ("had the remover seen this event?") | Direct: ancestry. | A chain alone says nothing across authors; it needs a seen-vector (author to last seq and hash, up to 25 x 40 bytes per event) which is a compressed DAG anyway. |
| Size per event | up to 8 x 32 bytes of parents | 4 bytes of sequence plus a 32-byte previous hash, plus the vector if used |
| Equivocation (two different events with one sequence number) | Not a special case: two concurrent events by one author are both judged by the ordinary rules, and Pathweft reports `conflict: author_fork`. | Explicit and cheap to detect. |
| Missing-event detection | Tips exchange (section 7) | "I lack your event 7" |
| Cost of a rejected event | Descendants are rejected; honest authors cite accepted tips only, so a later event does not cite the rejected one. | A rule that every event must cite the author's previous event would make one rejected event mute its author for good. |

**Recommendation: DAG.** It is the only structure that answers the strong-removal question directly, it needs no per-author counter that can be poisoned, and the extra size is small at 25 members. A per-author sequence number was left out on purpose (a mandatory "cite your previous event" rule conflicts with citing accepted tips only); if the advisor wants equivocation to be a first-class offence it can be added later as a report-only field.

## 3. Validity of one event (past only)

Let `anc(e)` be the set of ancestors of `e` (via `parents`, transitively) and `S(e)` the member map obtained by replaying `anc(e)` with the canonical order and effects of section 4.3. An event is **locally ok** when all of these hold:

1. Structure: well formed, `wire` at most 520 bytes, signature verifies under the author's public identity, all parents present and themselves locally ok, `group_id` equals the `event_id` of the single create event that is an ancestor (a create has no ancestors), the author's identity is known from `anc(e)` (the creator in the create event, or an `identity` in an add whose node ID equals `author`), and the three caps of section 1 hold.
2. Authority in `S(e)`:

| type | requires |
|---|---|
| add | author is admin; the new node ID is not in `S(e)`; `|S(e)| < 25`; `replaces` is zero or names an id that was a member somewhere in `anc(e)` and is not in `S(e)` |
| remove | author is admin; target in `S(e)`; target is not the author; if the target is an admin there are at least 2 admins |
| promote | author is admin; target is a non-admin member |
| demote | author is admin; target is an admin; at least 2 admins |
| leave | author is a member; if an admin, at least 2 admins |

Only members matter: a person who is not in `S(e)` cannot author anything but is not otherwise punished. There is no special power for the creator after the create event.

**Reported reason (decided 4 December 2026, D-20).** An event can fail several rules at once. The reason it is reported with (`rejected_event {reason}`, section 9) is the first that applies in this order; the order never changes which events are accepted. Decoding (section 1) reports the first check that fails while the bytes are read from the start: length bounds, version, type, parent count, parent bytes and their order, the create's zero group id, then the body fields in their order, then the content of each field. Local checks (this section): wrong group, a parent not locally ok, author identity unknown, bad signature, the caps of section 1, then authority, where *author is not a member of `S(e)`* comes before *author is not an admin*, and then the per-type rules of the table in row order. The exact list of codes is in the reference implementation (section 11, item 9).

## 4. Resolution: strong removal and concurrent admins

### 4.1 Definitions

`x` and `y` are **concurrent** (`x || y`) when neither is an ancestor of the other. **Restricting** events are remove and demote. Let `q` be a locally ok restricting event and `x` a locally ok event with `x != q`, `author(x) = target(q)` and `q || x`. Then **`q` attacks `x`** when `q` is a remove, or `q` is a demote and `x` is one of add, remove, promote, demote (admin-only types). This is strong removal: whatever the removed (or demoted) person did that the remover had not seen, including events written with old parents on purpose ("backdated"), is attacked.

**Mutual pair.** If `x` is itself a remove or demote with `target(x) = author(q)`, `q` and `x` form a mutual pair, and only the one whose author is more senior (rank rule below) keeps its attack on the other; with equal ranks neither does. Of a pair that has a winner, the winning event is its **senior event** and the other its **junior event**. The junior event never attacks its senior event.

**The junior event's attacks on the senior event's past (two rounds).** The attacks defined above are called the *literal attacks*. RESOLVE evaluates the attack relation twice (4.2).
- *Round 1 relation:* the literal attacks, except that a junior event `j` does not attack any event that is an ancestor of its senior event `s` (an event in the past of `s`). Round 1 gives `ACC1`.
- *Round 2 relation:* the round 1 relation plus, for each junior event `j` whose senior event `s` is not in `ACC1` (rejected, or undecided, in round 1), the literal attacks of `j` on events `x` in the past of `s`, except that `j` does not attack `x` again when some event `r` in `ACC1` is a remove or demote with `target(r) = author(x)` and `author(r) != target(r)` (not a step-down) and `x` is an ancestor of `r`.
The result of RESOLVE is the grounded evaluation of the round 2 relation. In plain words: the junior of a duel may not attack what the senior had already seen, unless the senior is out of the game anyway for another reason; and what an accepted removal of a person had already seen of that person stays, even if a lagging junior also removes them (worked example 2). Both rounds are plain functions of the set of events, so the result does not depend on arrival order.

*Changed on 4 December 2026 (owner decision D-19, PENDING S-29): the two-round rule replaces the earlier single attack relation, under which a duel could end with the senior side not winning.*

**Seniority is judged inside each event's own past.** `rank(e, m)` is the minimum, over the events `g` in `anc(e)` that make `m` an admin (the create event by `m`, or a promote of `m`), of the pair `(|anc(g)|, event_id(g))`; lower is more senior. In a mutual pair `q`, `x` the attack of `q` on `x` survives when `rank(q, author(q)) < rank(x, author(x))`. The creator is senior to everyone they promoted; later promotions are more junior. Because each side is ranked only from grants it cites, a grant that RESOLVE rejects (for example a promotion backdated by an admin who was removed) can never lift anyone's rank: an event that cites it is rejected with it. (A first version ranked each member from every locally ok grant in the log; the model showed a removed admin's rejected backdated `promote(C)` then made C senior and flipped a duel, example 11. The two versions are in the scratchpad, not committed.) The measure uses neither clocks nor arrival order. Its remaining weakness is that the promoter chooses the promotion's parents (section 10).

### 4.2 Algorithm RESOLVE(E)

Input: all events a node holds (the structurally decodable ones). Output: the accepted set `ACC` and the member map.

1. `OK` := the locally ok events (section 3), computed in canonical order so that each event's past is known.
2. Build the literal attack relation on `OK` (4.1) and find the mutual pairs with their senior and junior events.
3. Grounded evaluation of the **round 1 relation** (4.1): `ACC := {}`, `REJ := {}`. Repeat until nothing changes: an event enters `REJ` if one of its parents is in `REJ` or one of its attackers is in `ACC`; an event enters `ACC` if all its parents are in `ACC` and all its attackers are in `REJ` (an event with no parents and no attackers, the create, enters at once). Call the result `ACC1`; events in neither set are undecided.
3b. If there is no mutual pair with a winner, `ACC1` is the final `ACC`; whatever is undecided is rejected. Otherwise form the **round 2 relation** (4.1) from `ACC1` and run the same grounded evaluation on it. Whatever is still undecided (a cycle of attacks, or a cycle through ancestry, section 10 (d)) is rejected.
4. Members := replay of `ACC` in canonical order (4.3).

A rejected event is reported `parent_rejected` when one of its parents is in `REJ` (even if an accepted event also attacks it), else `attacked` when an attacker is in `ACC`, else `undecided` (D-20).

**Several duels.** An event can be the junior event of several mutual pairs. The round 1 and round 2 rules of 4.1 apply to each pair separately, that is, for each of its senior events (D-20).

This is the *grounded extension* of the attack graph from argumentation theory (Dung 1995; from memory, not re-read): accept what nobody accepted attacks, reject what an accepted event attacks, and treat the undecided remainder as rejected, so a closed cycle changes nothing.

### 4.3 Canonical order and effects (normative)

**Canonical order** of a set `X` that is closed under parents: repeat: among the events of `X` whose parents are all already placed, pick the one with the smallest key `(class, event_id)` and place it. `class`: create 0; add and promote 1; leave 2; demote and remove 3 (grants before restrictions among events that are ready together). Ids compare bytewise.

**Effects**, applied in that order: create sets the members to `{creator: admin}`. add inserts the member as a non-admin if absent and fewer than 25 members (otherwise a no-op reported as `conflict: member_cap`). remove deletes the target; promote makes a member an admin; demote makes an admin a member. leave deletes the author. **Last-admin guard:** a remove, demote or leave that would leave no admin is a no-op and is reported as `conflict: last_admin_kept`. So **every resolved state has at least one admin, by construction** (decision 2).

Replay order matters only for concurrent events that do not commute: the guard (two admins leaving at once: the one that comes first in canonical order stays), a concurrent add and leave of the same member, and the 25-member cap. The model found order-dependent states in 177 of 3000 random runs (a deliberately adversarial generator: 8 actors, sparse views, any action); 171 of them had a concurrent pair on the same member or a single remaining admin, the 6 others my classifier did not explain. They are deterministic because the canonical order is normative; they are not a security decision (the seniority rule decides hostile duels before the guard is reached), but an attacker may choose event contents to affect an id and so which of two such concurrent events wins (section 10).

## 5. Worked examples

Names: A, B, C, X, H, K are members; "(t)" marks the creator. `->` means "cites". Results are from the model.

| # | History | Result |
|---|---|---|
| 1 | A(t) adds B, C and promotes C. A removes C; C, not having seen it, concurrently adds M (cites the promotion only). | `remove(C)` attacks `add(M)`. **add(M) rejected**, M never appears. Strong removal. |
| 2 | Same, but A saw C's add of M before removing C (the remove cites it). | The add is an ancestor of the removal, not concurrent. It stands and M stays a member until separately removed; the app sees `introduced_by` C, a removed member. |
| 3 | A(t) promotes B and C. A removes C; C concurrently adds M. B, before seeing the removal, writes `add(N)` citing C's add of M; B then writes `add(O)` citing only accepted tips. | `add(M)` is rejected (example 1); `add(N)` is rejected because its parent is, although B is a perfectly good admin; `add(O)` is accepted, so B is not muted. In the random runs (3000 histories, about 42,000 events, authors citing accepted tips only) 455 events (about 1%) were rejected only because a parent was, not because anything attacked them; 276 of those were by authors who were never removed. The app is told and may re-issue. |
| 4 | Admins A (creator) and B promoted later. A removes B while B removes A. | Mutual pair. A is senior, so A's removal attacks B's; B's does not attack A's. **Only `remove(B)` stands**; one admin remains. The group is never empty of admins. |
| 5 | As 4 but with a third admin K. | Same: A and K remain. (With the alternative "both removed", K alone would remain; see O1.) |
| 6 | H (creator) and a compromised admin X. H removes X; X, with an old parent, writes `remove(H)`. | Mutual pair; H senior, so X's `remove(H)` is rejected; X's other events concurrent with `remove(X)` are rejected too. |
| 6b | The senior admin is the compromised one: X (creator) and J. J removes X; X backdates `remove(J)`. | X is senior: X's removal stands and J's is rejected. **A compromised senior admin always wins a duel and no time limit applies**: a backdated event is concurrent with any later removal. The ERA paper on duelling admins makes this backdating point against seniority orderings (O1). |
| 7 | A removes B while B (not removed by anyone else) removes C, all concurrent. | `remove(B)` attacks `remove(C)` (B is its author). B is gone; C stays. |
| 8 | A removes B, B removes C, C removes A, all concurrent (three admins, D a fourth admin). | No mutual pair. Each removal is attacked by an undecided event; nothing is accepted first. **All three removals are rejected** and A, B, C stay admins (D unaffected). A cycle changes nothing. |
| 9 | Two admins leave at the same moment while they are the only two. | Both leaves are locally ok. In the replay the first in canonical order is applied and the second becomes `conflict: last_admin_kept`. One of them stays admin and is told. |
| 11 | Admin A (creator) promotes R, B, then C (R shallow, B and C deeper) and removes R. R, concurrently, backdates `promote(C)` citing only the early promotion of R. B and C then remove each other. | The backdated promotion is attacked by `remove(R)` and rejected. Ranked inside their own pasts, B is senior to C, so `remove(C)` stands. (Ranking from all locally ok grants would have made C senior and C would have won: the first version of the rule, caught by review.) |
| 10 | The same log delivered to Carol in five random orders, with the child before its parent in one of them. | The child waits in the buffer (section 7); once its parent arrives the set is identical and so is the state. |

## 6. How the researched systems handle this

- **p2panda** (group-encryption post; the `p2panda-auth` README). Its membership is a signed hash DAG; the default resolver is "strong removal": removing or demoting a manager invalidates that manager's concurrent actions and, transitively, their dependents; two managers who remove each other concurrently are **both removed** and their other concurrent actions are invalidated; a removed and re-added member keeps the concurrent actions invalidated; resolvers are pluggable. What I took: the DAG, the concurrency test, the transitive invalidation. What I changed: mutual removal goes to the senior admin (decision 2 forbids a group with no admin; "both leave" can empty it), and the rule is written as a grounded fixed point because the three-way cycle has no defined outcome in the summary I read. The post describes a pre-release design.
- **Matrix state resolution v2** (room spec). Power events (power levels, join rules, kicks and bans) are sorted by reverse topological power ordering with ties broken by power level, `origin_server_ts` and event id, then non-power events by mainline position; each event is re-checked against the state built so far. Authority and ties lean on timestamps and ids that the sender controls, which an attacker can grind or backdate. I took the idea of resolving power-reducing events before the rest; I did not take timestamps or id ties for any authority decision.
- **ERA, "Epoch-Resolved Arbitration for Duelling Admins" (PaPoC 2026, Dougal).** States the problem exactly: two equal admins demote each other; seniority centralises authority and lets a demoted senior backdate a retaliation; event-based ordering lets either side win ties; it proposes an external finality node, which a serverless mesh does not have. Read via a summary.
- **Signal groups v2.** I did **not** find a serverless rule set: the 2019 technology preview and the Chase-Perrin-Zaverucha paper (CCS 2020) describe an *encrypted membership list ordered by a server* ("the server enforces who may modify"). The brief's premise of "server-less admin rules" is unsupported by what I read, so nothing was taken from it beyond the two roles. The blog says concurrent updates in the old scheme had no authoritative answer.

## 7. How events travel, the newcomer, and catch-up

No new network layer: the node already sends sealed copies, receipts and mailbox deposits. Two new inner payload kinds (`group_events` and `group_have` in the group-messages spec), carried in `Secure` (or the plain payload when no session exists, as today):

- `GroupEvents { group_id, events: [wire, ...] }`: 1 to 3 events in canonical order, each at most 520 bytes, base64url in JSON (about 2.1 KB for three, inside the 4096-byte inner limit; not measured against the mailbox crossover, a required test).
- `GroupHave { group_id, tips: [event_id, ...], count: u16, digest: 32 bytes, version_hint: u8, after: event_id }`: the sender's **childless events among all stored structurally valid events, accepted or rejected** (the 8 smallest ids if there are more), the number of stored events and `SHA-256` of their ids sorted ascending. Rejected events must be synced too: whether an event is rejected can depend on events the receiver lacks (a cycle of removals is only recognised as a cycle when all three are held), so two members with equal accepted tips but different rejected events could resolve differently.
- **`version_hint` (additive, decided by the owner on 4 December 2026 (D-17), E-13 Q7).** One byte: the highest group-log version (the `version` byte of events, section 1) that the sender's Pathweft understands. A sender supporting only version 1 must send `1`. A receiver must accept every value from `1` to `255` and must not treat a value it does not know as malformed (so it cannot trigger the 20-malformed-events-per-hour rule, section 10); only `0` is malformed. A receiver may remember the latest authenticated value per peer. Its only purpose is to let a later version send newer events (such as a snapshot, see the later-versions section) to a peer that has said it understands them, and never to a peer that has not. The same field is required in the group-messages spec's `group_have` payload ([group-messages-spec §4](group-messages-spec.md#group-version-hint)); it is defined only here.
- **`after` (the page cursor, added in the second E-7 part 2b review, owner decision D-23, 5 December 2026).** One event id, or 32 zero bytes for "from the start". Without it, a log with more than 8 childless events could never be copied in full. The answer to a summary lists at most 12 events, and it always chose the same first 12. A receiver that already held those 12 asked again and got the same 12. `after` fixes this. The asker puts in `after` the id of the last event of the last batch it received from this peer, so the answerer carries on behind that event in its own canonical order. A batch that held only events the asker already had still moves the cursor, so the exchange cannot stall on duplicates. If nothing is left behind the cursor, the answerer starts once from the front, so events the asker lost are still found. A new session resets the cursor to zero. `after` adds 64 hex characters in the JSON and keeps `GroupHave` well inside the 4096-byte inner limit (the size test measures a summary with all 8 tips). It is part of the authenticated inner payload. A missing or malformed `after` is a malformed payload.

**Publishing.** The author applies the event locally first, then sends it to every member of the old and new state (a removed member gets their own removal so their app can say so; they get nothing later). Since E-70 (D-65), a member who has the removed person as a contact also passes the removal on to them once, and answers their summary only with the removal and the events it cites ([groups-2c-design](groups-2c-design.md#a-removal-reaches-the-removed-person-e-70-d-65)). One sealed copy each, an ordinary outbox entry (24-hour limit, 64 slots; at most 4 live group-log entries per peer). Group copies never fill the outbox completely: they leave `2 × HELLO_RESERVE_SLOTS` = 32 slots free, 16 so forward-secrecy hellos can still be queued and 16 for the owner's own messages (owner decision D-23). A finished group copy (delivered, expired or cancelled) is removed from the outbox automatically, because its signed events already live in the group log (confirmed by the owner, D-23).

**Owed publications (D-23).** A copy that cannot be queued (the 4-live limit, the reserve, a missing route) or a crash between saving the log and queuing the copy would lose the publication. The change itself is never lost, but the peer would hear of it only through a later summary exchange, and a removed peer would not start one. So the author keeps a durable, bounded "owed" mark for each (group, peer): the ids of events still to be sent, at most `MAX_BATCH × GROUP_LIVE_PER_PEER` = 12 per peer, at most `MAX_CONTACTS` = 256 peers (existing numbers, no new limit). The mark is saved with the log in one atomic write, retried on start-up and on the existing one-minute tick, and cleared when the copies have been queued. An owed event beyond the 12 falls back to the summary exchange.

**Group messages carry `log_tips`**: up to 8 event-id prefixes of 8 bytes, the sender's childless events as above (this is decision 5's fingerprint idea; membership events are a separate DAG, not messages in the message trail, see O9). A receiver that fails to recognise any one of a sender's prefixes answers with `GroupHave`.

**Catch-up (tips exchange).** On `GroupHave` from a peer: if `count` and `digest` equal its own, nothing is sent (the exchange ends). Otherwise it sends the events it holds that are not ancestors-or-equal of the peer's tips it knows, in canonical order starting behind the peer's `after` cursor, at most 12 per answer (4 messages of 3, the per-peer live limit above); if some of the peer's tips are unknown to it, it also sends its own `GroupHave` back, so the peer pushes what it lacks. At most one answer per peer and group per 10 seconds. A peer that still lacks events sends another `GroupHave`; the exchange ends when the two sets are equal. If more than 8 events are childless the lists are truncated and equality is judged by `count` and `digest` alone. Both peers must be current members for the exchange: a summary from or for a non-member is dropped before the log file is read, and a group is announced only to peers who are current members. Incoming summaries have their own allowance of 64 per sender per group per hour, separate from the 64 for `GroupEvents` batches (D-23). An answer whose summary and local log are both unchanged since the last completed answer is not sent again (`repeat_summary`). The node remembers the fingerprints of completed answers in a small cache that is cleared by a new session or a change to the log, so waiting out the 10-second spacing does not make a repeat worth answering. An authenticated plain (no session) summary counts as seen, so a replay of it is dropped. A partly queued answer is retried without re-queuing the chunks that still have a live copy. A chunk whose copy was cancelled or expired is sent again. A node sends `GroupHave` when a session with a member becomes established, on start-up after more than 7 days idle, and when an event waits for a missing parent. This also repairs a member who was offline longer than the 7-day relay mailbox, as long as one member still holds the events. A `log_gap` means an event is missing for now. Catch-up is needed to tell whether another member still holds it (D-22, 4 December 2026).

**Newcomer.** The adding admin sends the first 12 events of the log (canonical order, 3 per message, the per-peer live limit); the newcomer pulls the rest with `GroupHave` (12 per answer, one answer per 10 seconds: a 50-event log needs about 4 rounds). **Worst-case catch-up time (D-23).** An answer is sent as batches of three events, and a sender may send 64 batches per group and peer per hour. A near-full 1024-event history is about 342 batches of three, so the newcomer needs about 342 / 64 = 5.3 hours, in practice 5 to 6 hours, and this is a lower bound that ignores lost copies. The earlier "about 15 minutes" counted only the 10-second spacing. The fix for this is snapshots (see the later-versions section), not a higher limit. Until the person accepts, the log sits in `pending_invites` (at most 8, 7 days), accepted only from an existing contact and only if the sender is an accepted admin, the log resolves, and the newcomer's own identity is a member. The group's app is told (`invited`); the person accepts or declines in the Pathweft app, never through the group's app alone (owner decision D-6 A2, 1 Dec 2026). Accepting creates the group, registers the other members as group-only peers (section 8) and queues hellos ([forward secrecy: Groups](forward-secrecy-spec.md#groups)). Declining sends a signed `leave` if the log put them in.

**Who may send group events (D-23).** A pinned, unblocked contact may send `GroupEvents` for a group only if it is a current member of that group, or it is named by an `add` (or the `create`) whose signature has been checked and whose admin authority the resolver accepted. An add that is still waiting for its parents, an add whose signature was never checked, and an add the resolver rejected (for example one written by a non-admin) do not make the named contact eligible. This is a cheap pre-filter run in memory before the log file is read; the exact checks still run on the resolved log. The owner's block list is checked again after the group lock is taken and before anything is saved, so a block that lands while a batch waits for the lock stops that batch: nothing is written to the log or the receipt cache for a blocked sender. `GroupHave` stays current-members-only on both sides. A group id the node does not hold is dropped from an in-memory index of local groups before any blocking work or file read.

**Events with missing ancestors** wait in a buffer of at most 64 events and 64 KiB per group and 16 per sending contact; the oldest go first when full and everything older than 7 days goes; each waiting event triggers a rate-limited `GroupHave`. Buffered events are not part of any state. Once an event's whole ancestry is held, the node checks the event at once. A copy whose author is still unknown is held unchecked under section 10.

**Recomputation.** After each batch that changes the held events, the node runs RESOLVE over the whole held set, up to the 4096-event store bound in section 10. The 1024-event limit in section 1 applies to each event’s own history. The node compares the result with the previously reported state (D-22, 4 December 2026). Late events can change what was accepted (a removal can arrive after the removed member's add was acted upon). This is **eventual consistency**: until a member learns of a removal it may still send to the removed person or to someone they added. Pathweft marks such changes `retroactive` and cannot prevent the window; no design without agreement can (O10).

## 8. Group-introduced keys, key changes, what apps see

**Trust (decision 3).** An accepted `add` makes the identity a member of this group only. Pathweft keeps a group-peer entry per identity: the identity, the groups listing it, `introduced_by` (the author of its add; the creator for the creator). It is not a contact. Such a peer may send and receive only group payloads for a group both belong to, plus the receipts, hellos and session resets those need; it can never send an ordinary contact message. The entry goes when no accepted group lists it.

**Per member the app sees:** node ID, public identity, role, `label` (the admin's chosen hint, not an identity), `introduced_by`, the add event id, `verified` (true when the identity is a pinned full contact), `key_state` (`accepted` or `pending`).

**Upgrade.** When the person is verified with a QR code or the 30-digit code, the normal add-contact flow pins the card's identity. If it equals the log's, `verified` becomes true locally (no log event; `member_verified` is reported). A card with the same label but another identity is treated as a different person, as in [contacts](contacts.md).

**Key change.** A member's key is never replaced in place. An admin writes `remove(old)`, `add(new, replaces = old)` and, if the old key was an admin, `promote(new)`, as one bundle (three events, one message). Because it is made of ordinary events it needs the ordinary admin authority and has no concurrency rule of its own (a first design with a `rekey` type was dropped after the model found two concurrent rekeys to one new key resolved by id order). The new key is accepted by the log at once so everyone converges; **locally it is `pending`**: Pathweft reports `key_changed_pending` and does not send group messages to that key until the person accepts the change in the Pathweft app or verifies the person, which is how decision 3's "never silently" is kept (D-6 A2, 1 Dec 2026: the group's app is told but cannot accept on its own; an earlier draft had the app call `accept_key_change`). The old key receives nothing. An admin can claim any former member as the old key; that is the cost of decision 3.

## 9. What Pathweft reports and what apps decide

Reported (a notification is not the record; the log is): `invited {group, name, introduced_by, members}`, `member_added {group, member, introduced_by, event}`, `member_removed {group, member, by, reason: removed | left | conflict}`, `role_changed {group, member, from, to, by}`, `key_changed_pending {group, member, old, new, by}`, `member_verified`, `conflict {group, kind, events}` with `kind` one of `author_fork` (one report per author: every locally ok event of that author that is concurrent with another of theirs), `mutual_removal` (one report per pair of people: every event in a mutual pair between the two, and which of those events were the senior event of a pair; the two people are listed sorted, the same person twice for two concurrent self-demotions by one admin, and with equal ranks no event is senior), `cycle`, `last_admin_kept`, `member_cap`, `rejected_event {reason}`, `log_full`, and `log_gap {group, missing}`. A change caused by a late event carries `retroactive: true`. A reversal has `by: null` when no single author caused it (D-22, 4 December 2026).

The person decides, in the Pathweft app: whether to accept an invitation or a key change (D-6 A2, 1 Dec 2026). Apps decide: how to warn about `retroactive` changes and about admin removal, whether to leave after a conflict, what a removed member's past messages look like, display names, and any policy beyond two roles (voting and approval by an admin identity, decision 2). Pathweft also tells the app the cost: one sealed copy per member.

## 10. Abuse and limits

- **Flooding by a malicious admin:** the validity caps of section 1 (255 events per author in a past, 1024 per group, 32 reserved) are deterministic, so members cannot disagree about them; an event over a cap is reported `log_full`. Add/remove churn burns 2 events per cycle, so an admin who exhausts their own 255 stops. **A removed admin can still write many backdated events. They are all rejected (example 1) but cost storage, and they do not count against the caps because each has a small past.** The 4096-event storage bound answers that; once it is full a node drops rejected events first (oldest arrival), then refuses new unknown events. **This is the one case where members can end with different event sets and so different states: honestly non-convergent under a flood, accepted for version 1 (owner decision O13, 1 Dec 2026; the later fix is E-13).**
- **Eviction and deferred limits (D-23, 5 December 2026).** When the 4096-event store is full, version 1 removes the oldest rejected event first and refuses a new event when none is left. That stays as it is. Two gaps are deferred to E-7 part 2c: a per-node cap on the number of group files, and recovery after both admins removed each other while apart and both queued copies were lost (neither side then starts a summary exchange with the admin it considers removed).
- **Malformed, oversized, unsorted parents, wrong group id, bad signature:** dropped at once and counted per sending contact within the affected group. A contact with 20 malformed events in that group in an hour is ignored for the group for an hour (wall clock when set, else per start). A wrong-group copy is never stored (D-22, 4 December 2026).
- **Forks:** two concurrent events by one author are judged by the ordinary rules; `author_fork` is reported, once per author (D-20: a report per pair of events grows with the square of a hostile author's events; 4,000 of them would mean about 8 million reports).
- **Intake rate:** at most 64 `GroupEvents` messages per group per sender per hour (incoming `GroupHave` summaries have a separate allowance of the same size, charged before any file read); a copy whose id is already held by a copy whose signature checked is dropped as a duplicate before any signature check. A copy of an unknown id has its signature checked first: a copy that fails is dropped (counted as `bad signature` against the sending contact) and does **not** claim its id, so a later copy of the same id with a valid signature is still taken. (The id covers `M` only, so two copies of one id carry the same event and differ only in the signature; without this rule a copy with a damaged or forged signature arriving first would make a node discard the genuine event as a duplicate, and nodes that received the copies in different orders would end with different event sets.) *(Changed on 4 December 2026, owner decision D-19, PENDING S-30.)* Clarified by D-20 and D-22: (a) a copy can be signature-checked only once its whole ancestry is held, so a copy with a missing ancestor claims nothing yet; the node keeps the distinct copies of a waiting id and the first that checks claims it; (b) when every copy of an id fails its signature, the id is not held, and an event citing it waits as `missing_ancestor` (section 7 buffer), not `parent_not_ok`; (c) if a parent is not locally ok or the author is unknown, keep the first copy unchecked. If the author’s key later becomes available, a copy whose signature checks can replace it. A wrong-group copy follows the drop rule above.
- **Known weak points, stated plainly.** (a) Seniority is backdatable by an admin who is still accepted: Y can promote accomplice X with old parents so X outranks honest admins. A grant by a removed admin cannot do this (it is attacked, and an event citing it is rejected, example 11), but one by an admin nobody has removed yet can, and Y already has full admin power at that moment. (b) A compromised senior admin wins every duel and cannot be evicted by juniors alone (example 6b). (c) Canonical-order ties (section 4.3) can be nudged by whoever writes the events; they matter only for the non-commuting cases listed there. (d) A cycle of three removals changes nothing and an admin who is part of it stays. The same holds for a cycle that runs through ancestry (an event attacks the author of an ancestor of the event that attacks it, for example S1 demotes J citing X's `leave` while J's own removal of X attacks that `leave`): the events on the cycle are undecided and so rejected, the same on every node. The model found these on about 3 percent of the random histories with sparse views (13 of 400, tame profile); no property was violated by them. (e) Past-state authority replay uses the canonical order too, so a contrived three-way role conflict could in principle depend on ids; the model did not show an authority change from this but did not search for it.

## 11. Required tests

1. **Encoding known answers:** a fixed-seed log (create, add, promote, remove, demote, leave, an add with `replaces`) with `M`, `event_id`, signature and `wire` hex, produced by the Python reference and compared byte for byte with Rust; RFC 8032 vector for the signer.
2. **Strict decoding:** every malformed class in section 1 (wrong version, type, lengths, trailing byte, 9 parents, 0 parents on non-create, duplicate or unsorted parents, bad `group_id`, name and label alphabet, invalid identity), a wrong signature, a signature made for another domain, an event for another group.
3. **Local rules:** each row of the section 3 table accepted and rejected (non-admin add, remove self, remove last admin, promote an admin, `|S| = 25`, `replaces` of a never-member).
4. **Worked examples 1 to 11** as fixtures with expected accepted set, rejected set, members and reports.
5. **Property tests** (random DAGs from sparse member views, authors citing accepted tips): (i) the result depends only on the set: any permutation of the input and any arrival order with buffering give the same `ACC` and members (the model ran permutations of the input only; arrival with buffering was not run); (ii) **strong removal:** for every accepted remove `q`, no event by its target concurrent with `q` is accepted, and for every accepted demote no admin-only event of its target is, except in a mutual pair (the model skipped mutual pairs in this check and ran them as examples); (iii) a removed member's concurrent add is rejected; (iv) admin-versus-admin removal resolves identically at every member, the senior side wins, and every resolved state has at least one admin; (v) every accepted event's parents are accepted; (vi) incremental processing equals the batch function. (Model, five runs of 1500 histories: the input-permutation form of i, ii as worded, v and "never zero admins" held; iii and iv were run as examples; vi and the arrival-order form of i were not run.)
6. **Mutation checks** (each must fail a named test): rank from all grants in the log instead of the event's own past (example 11); drop the concurrency test in the attack relation; attack in both directions in a mutual pair; remove seniority (id order instead); drop the descendant rule; drop the last-admin guard; accept unsorted parents; skip the domain prefix; let the id cover the signature; accept an event whose `group_id` differs from its root; do not reject a cycle; resolve in arrival order.
7. **Transport:** a 24-member fan-out and a 100-event newcomer log pulled in 12-event rounds fit the outbox (64 slots) and a relay mailbox copy with three events per message; a message lost at every position is recovered by `GroupHave`; a buffered child is accepted after its parent; replayed, duplicated and flooded events change nothing; `GroupHave` rate limits hold; a pending invite from a non-contact is dropped.
8. **Trust:** a group-only peer cannot send an ordinary text; `key_changed_pending` holds group sends; verification upgrades `verified`; a card with a different identity does not.
9. **Cross-check with a second implementation:** `scripts/group_membership_reference.py` (standard library only; extends the pure-Python Ed25519 of `scripts/identity_v2_reference.py` with signing) written from this text alone by a different agent, and `scripts/group_membership_transcript_inputs.py` generating `docs/groups-membership-transcript-input.json` (committed): fixed identities from labelled SHA-256 seeds, a list of scenarios (examples 1 to 11, random DAGs with their arrival orders, malformed and oversized events). Each implementation writes per scenario the event ids, the verdict and reason per event, the canonical order, the final members, and the reports; the two outputs must be byte-identical. Disagreement is settled against this text.

## 12. Decisions

All thirteen points are decided by the owner, each by accepting the recommendation: O3 and O9 on 20 Nov 2026, the other eleven on 1 Dec 2026 (PENDING D-5). The spec above was already written to the recommendations, so no rule in sections 1 to 11 changed (only the status notes on O8 in section 1 and O13 in section 10). On 4 December 2026 (D-17) two additive fields were added to sections 1 and 7: `channel` in `create` and `version_hint` in `GroupHave`. The questions of the later-versions section at the end were decided the same day. Deciding does not approve building groups (E-7). On 4 December 2026 (D-19) the mutual-pair rule of section 4.1 and steps 2 to 4 of section 4.2 were replaced by a two-round rule (S-29: under the old rule a duel could end with the senior side not winning), and the duplicate rule of section 10 now holds an id only for a copy whose signature checked (S-30); found by the independent Python reference, models in `scripts/group_membership_fix_candidates.py`. On 4 December 2026 (D-20) the owner settled the points the two implementations found unspecified: the order of reported reasons (sections 3 and 4.2), the intake readings of section 10, the junior of several duels (4.2), one `author_fork` report per author and one `mutual_removal` report per pair of people (sections 9 and 10), and the identity check of section 1 was aligned with identity v2. Follow-ups: the outside review of the weak points, including the two-round rule (O12, S-27) and the later log changes (O7, O13, E-13), in [PENDING](../PENDING.md).

| # | Point | Recommendation | Status |
|---|---|---|---|
| O3 | The only admin leaves or disappears | A last admin's leave or demotion is refused (promote someone first). If the only admin's phone is lost for good, the group has no admin forever in version 1; apps urge two admins and offer "start a new group from this one" (members keep each other's keys). Majority recovery is possible later but is an attack surface. | **Decided** 20 Nov 2026 |
| O9 | Membership as its own DAG, not part of the message trail | Separate DAG; its tips ride in every group message, so catch-up uses the same fingerprint idea. This supersedes the wording of [groups.md](groups.md) decision 5 ("membership events ride the same trail"). | **Decided** 20 Nov 2026 |
| O1 | Two admins acting against each other at once | The admin who has held the role longer wins (example 4). Alternatives: both removed (p2panda; honest, but can leave no admin, which decision 2 forbids) or the group freezes. Trade-off: seniority protects against a junior admin whose key is stolen, but a compromised senior admin (usually the creator) wins every duel; "both removed" avoids that when there is a third admin. | **Decided** 1 Dec 2026 |
| O2 | May an admin remove or demote another admin? | Yes, admins are equal; the app warns before it and about the race. The alternative (only self-demotion) removes duels but also the only cure for a rogue admin. | **Decided** 1 Dec 2026 |
| O4 | May members leave on their own? | Yes, immediately and without approval; final unless an admin adds them again. | **Decided** 1 Dec 2026 |
| O5 | Does the creator keep special power? | No, only the seniority tie-break. | **Decided** 1 Dec 2026 |
| O6 | Key change | Remove + add-with-replaces (+ promote), held for local acceptance before messages go to the new key. Alternative: send at once and only warn (weaker than decision 3's "never silently"). | **Decided** 1 Dec 2026 |
| O7 | Event cap | 1024 events, 255 per author (section 1; this row said 256 until 1 Dec 2026), no compaction in version 1; a "snapshot" event can come later. A busy group would eventually need a new group. | **Decided** 1 Dec 2026 |
| O8 | Names | ASCII only in version 1 (byte-exact Unicode validation across implementations is a second specification); apps keep display names. Say if non-English names in the log itself are wanted. | **Decided** 1 Dec 2026 |
| O10 | The window before a removal is known | Accept it, mark late reversals `retroactive`, tell users removal protects future messages only after each member has learned of it. A delay before new members receive messages would shrink the window at the cost of usability. | **Decided** 1 Dec 2026 |
| O11 | Consent to join | An invitation is held until the newcomer's app accepts; declining sends a `leave`. (Where it is accepted was settled by D-6 A2, 1 Dec 2026: in the Pathweft app.) | **Decided** 1 Dec 2026 |
| O12 | Hash and backdating limits of seniority (section 10 a to c) | Accepted rather than solved; an outside review should look at them before this is relied on (S-27). | **Decided** 1 Dec 2026 |
| O13 | Flooding by a removed admin | Rejected backdated events cost storage but not log capacity; the 4096-event storage bound is the only arrival-order-dependent rule. Accept in version 1 (a flood needs a stolen admin key and cannot change membership); a later version could exclude from storage any event whose author is already removed in the receiver's accepted state, at the cost of re-checking if the removal is reversed. | **Decided** 1 Dec 2026 |

## References (fetched 20 November 2026; fetch tool returned summaries, wording not verbatim unless stated)

- p2panda, group encryption: https://p2panda.org/2025/02/24/group-encryption.html (summary read: DAG, strong removal, mutual removal both leave, pluggable resolvers).
- p2panda-auth README (strong removal resolver, concurrency bubbles, re-adds, access levels): https://docs.rs/crate/p2panda-auth/0.5.2/source/README.md (summary read; later versions may differ).
- Matrix room version 2 state resolution: https://spec.matrix.org/latest/rooms/v2/ (summary read of the power-event and mainline ordering).
- Dougal, ERA: Epoch-Resolved Arbitration for Duelling Admins in Group Management CRDTs, PaPoC 2026: https://arxiv.org/html/2601.22963v1 (summary read).
- Signal private group system: https://signal.org/blog/signal-private-group-system/ (summary read) and https://signal.org/blog/pdfs/signal_private_group_system.pdf (found, **not read**).
- Dung 1995, grounded semantics: cited from memory, not re-read.
- Existing notes: [research-groups.md](research/research-groups.md), [research-forward-secrecy.md](research/research-forward-secrecy.md).

<a id="later-versions-draft-e-13-not-built-not-reviewed"></a>
## Later versions (E-13): decided design, not built

> **Status, 4 December 2026. Decided design, not built. Not reviewed by a second agent.**

This section designs the two follow-up changes recorded for later versions in section 12:

1. A **`snapshot` event** that compacts a group log near its 1024-event cap (owner decision O7, 1 Dec 2026, [PENDING](../PENDING.md) D-5).
2. **Not storing events whose author is already removed** in the receiver's accepted state, closing the section 10 backdated-flood case (owner decision O13, 1 Dec 2026, D-5).

Both rules preserve all existing version 1 design decisions: 25-member cap and per-member sealed copies ([groups.md](groups.md) decision 1), two roles with at least one admin and no special creator power beyond seniority ([groups.md](groups.md) decision 2; §12 O1, O2, O5), group-introduced keys that are never accepted silently ([groups.md](groups.md) decision 3; §12 O6; D-6 A2), no central leader and peer-based catch-up with honest gap reporting ([groups.md](groups.md) decision 5), two-key identity v2 ([groups.md](groups.md) decision 7; [identity-v2-spec.md](identity-v2-spec.md)), ASCII-only log names (§12 O8), Pathweft-app confirmation for invites and key changes (D-6 A2), additive versioning ([app-interface.md](app-interface.md) decision 8, D-7), and all existing version 1 limits and wire bounds (§1, §7, [protocol.md](protocol.md)).

Every new limit, threshold, and behaviour in this section was decided by the owner on 4 December 2026 (D-17); each is marked with its question number and summarised under [Decisions](#decisions-e-13).

### Snapshot event (compacting a log near the 1024-event cap — O7)

#### Why epochs and snapshots are needed

In version 1 (§1, O7), every event stays in the group's **hash DAG** (directed acyclic graph: a web of signed events where each event points back to the fingerprints of the latest events its author had seen, with no loops). Two version 1 caps bound a group forever:

- `MAX_EVENTS = 1024` events per group total (with positions 992 to 1023 reserved for `remove`, `demote`, and `leave` so an abusive admin can still be removed).
- `255` events per author in an event's **ancestors** (`anc(e)`, the earlier events reached by following `parents` links backward).

In version 1, once a group reaches those caps, no new members can be added and admins must start a fresh group (O7).

A **`snapshot` event** performs **compaction**: it writes one signed checkpoint summarizing the exact current member list, roles, and admin seniority order from the previous **epoch** (one chapter of the membership log). **Epoch 0** starts at the `create` event; each accepted `snapshot` starts the next epoch (`epoch = 1, 2, ...`). Inside each new epoch, the 1024-event group cap, the 992 restriction-only reserve, and the 255-events-per-author cap start fresh from the snapshot (which counts as event 1 of the new epoch). Every version 1 cap itself stays unchanged. The group's `group_id` never changes and remains the `event_id` of the original `create` event.

#### Who may sign a snapshot

Under [groups.md](groups.md) decision 2 and section 12 decisions O2 and O5, all admins are equal and the creator has no special power beyond seniority. Non-admin members cannot sign a snapshot.

**Q1.** A snapshot must carry one current admin’s signature. Decided by the owner on 4 December 2026 (D-17). A phone holding the previous epoch verifies the snapshot against that history. Phones that were offline across multiple epochs never trust an unverified snapshot silently (see [Offline members across a snapshot](#what-happens-to-a-member-who-was-offline-across-a-snapshot)).

#### When a snapshot may be written

Notice a real limit in version 1's arithmetic (§1, O7): because each author is capped at 255 events, a 1-admin group hits the author cap at 255 events, a 2-admin group at 510 events, and a 3-admin group at 765 events — all before the log ever reaches 768 or 1024 events. Waiting only for a group-wide event count near 1024 would strand 1- to 3-admin groups.

**Q2.** An admin may write a snapshot only if one of these conditions holds in its current epoch history (`anc_epoch(S)`). Decided by the owner on 4 December 2026 (D-17).

1. The current epoch already has at least **768** events (leaving 224 events before the 992 restriction-only reserve); **or**
2. Any current admin has already authored at least **200** events in the current epoch (leaving 55 events before the 255-per-author cap, so even a solo-admin group can compact without raising the 255 limit).

In both cases, positions 992 to 1023 of an epoch stay strictly reserved for `remove`, `demote`, and `leave` (§1), so no new `add`, `promote`, or `snapshot` is allowed once `|anc_epoch(e)| >= 992`.

#### Exact snapshot format and contents

All multi-byte integers are **big-endian** (most significant byte first, matching §1). The membership event version is independent of the network encoding version in [E-6](binary-encoding-spec.md). A `snapshot` uses event version `0x02` and type `0x07` with explicit **domain separation** (a unique text prefix before signing or hashing so signatures and IDs cannot be reused for another purpose, per [identity-v2-spec.md](identity-v2-spec.md)):

```
M = version (u8 = 0x02) || type (u8 = 0x07) || group_id (32) || author (32) || n_parents (u8, 1..8) || parents (32 x n_parents) || body
wire = M || signature (64)
signature = Identity::sign(b"pathweft/group-event/v2", M)
event_id  = SHA-256(b"pathweft/group-event-id/v2" || 0x00 || M)
```

Normal event types (`0x01` to `0x06`) keep their exact section 1 body layouts and `MAX_EVENT_WIRE = 520` limit. Within a version 2 group (one created with a `create` event of `version = 0x02`; see Q7 below), events use `version = 0x02` with those v2 domain strings. Retain the signed `create` event as proof of the group ID and app channel when pruning old epochs. Send it with snapshot onboarding or catch-up when the receiver lacks it. It stays outside the active epoch summary and does not grant membership by itself.

The `snapshot` body contains:

| Field | Size | Meaning |
|---|---|---|
| `epoch` | `u32` (4 bytes) | New epoch number (`prev_epoch + 1`; `1` for the first snapshot). |
| `prev_epoch_events` | `u16` (2 bytes) | Exact count of accepted events in `anc_prev(S)` (the previous-epoch ancestors being replaced). |
| `replaced_digest` | 32 bytes | **Digest** (cryptographic fingerprint): `SHA-256(b"pathweft/group-snapshot-anc/v2\0" || accepted event_ids of anc_prev(S) sorted ascending bytewise)`. Commits to the exact accepted history replaced by this snapshot (excluding rejected events, which can differ across phones under O13). |
| `name_len`, `name` | `u8` (1..48) + bytes | Group name carried from `create` (or the previous snapshot), obeying section 1 / O8 ASCII rules. |
| `n_members` | `u8` (1..25) | Current member count (`MAX_MEMBERS = 25`, [groups.md](groups.md) decision 1). |
| `members` | `n_members` entries | Sorted **strictly ascending bytewise by each member's 32-byte `node_id`**, so there is only one **canonical encoding** (one exact byte sequence for any state). |

Each entry in `members` contains:

| Field | Size | Meaning |
|---|---|---|
| `public_identity` | 64 bytes | Member's X25519 + Ed25519 keys ([identity-v2-spec.md](identity-v2-spec.md); its `node_id` is derived from this field). |
| `role` | `u8` (1 byte) | `0x00` = member, `0x01` = admin ([groups.md](groups.md) decision 2). |
| `seniority_order` | `u8` (1 byte) | For admins: `0, 1, ..., n_admins - 1`, assigned in strict ascending order of their section 4.1 `rank(S, m)` from the replaced epoch. For non-admin members: `0xFF`. |
| `label_len`, `label` | `u8` (0..32) + bytes | Active `label` from the member's active `add` event (empty for the original creator), obeying section 1 / O8 ASCII rules. |
| `introduced_by` | 32 bytes | `node_id` of the admin who wrote the member's active `add` event (`creator` for the original creator; [groups.md](groups.md) decision 3, §8). |
| `add_event_id` | 32 bytes | `event_id` of the member's active `add` event (`create` `event_id` for the original creator; preserves §8 app-visible fields across compaction). |

**Why `seniority_order` is stored explicitly (O1).** Without `seniority_order`, deleting epoch 0 would erase which admin was promoted earlier, and counting ancestors inside epoch 1 would wrongly make a newly promoted epoch-1 admin look senior to an admin carried over from epoch 0. With `seniority_order`, an admin's rank inside epoch `k >= 1` is computed from grants in `anc_epoch(e)` as the minimum of `(tier, depth, id)`:

- For an admin entry present in `S_k.members`: `(0, seniority_order as u32, 32 zero bytes)`.
- For a `promote(m)` event `g` authored inside epoch `k`: `(1, |anc_epoch(g)| as u32, event_id(g))`.

Every admin carried over from an earlier epoch (`tier = 0`) stays strictly senior to every admin promoted in a later epoch (`tier = 1`), and exact relative order among carried-over admins survives any number of snapshots. (A member who was demoted before `S_k` is not an admin in `S_k` and has `seniority_order = 0xFF`; if re-promoted in epoch `k`, they hold their new promotion's `tier = 1` rank.)

**Effect on `replaces` (key changes, §1, §3, §8, O6).** After compaction, an `add` event's `replaces` field (§3) can name a `node_id` that was a member in `S_k` or added in epoch `k` and is no longer a current member. Normal key-change bundles (`remove(old) + add(new, replaces = old)`, §8) work identically in the same epoch. Re-adding someone removed in an already-deleted earlier epoch simply uses `replaces = 32 zero bytes`.

#### Wire size and transport (exact arithmetic)

A worst-case 25-member single-signed snapshot is much larger than `MAX_EVENT_WIRE = 520` bytes (§1) because 25 `public_identity` fields alone take `25 * 64 = 1600` bytes:

- Fixed header + 8 parents + `epoch` + `prev_epoch_events` + `replaced_digest` + 48-byte `name` + `n_members` + `signature` = `(1 + 1 + 32 + 32 + 1 + 256) + (4 + 2 + 32 + 1 + 48 + 1) + 64 = 475` bytes.
- Each member entry with a maximum 32-byte label = `64 + 1 + 1 + 1 + 32 + 32 + 32 = 163` bytes (`131` bytes with an empty label).
- Total for 25 maximum-size members: `475 + 25 * 163 = 4,550` raw bytes (the maximum allowed snapshot size is `MAX_SNAPSHOT_WIRE = 4,608` bytes).

In **base64url** (a text format that expands raw bytes by about one-third for JSON), 4,550 bytes becomes 6,067 characters (about 6.2 KB in JSON). That exceeds the 4,096-byte `Secure` inner plaintext bound (§7, [protocol.md](protocol.md)), the `redelivery` wrapper limit, and the 16 KiB sealed mailbox copy bound when combined with envelope JSON ([protocol.md](protocol.md#size-bounds)).

**Q6.** Send snapshots in `GroupSnapshotChunk` payloads with up to 1,024 raw bytes per chunk. Reassemble within the 4,608-byte snapshot limit and check the full bytes against `snapshot_id = SHA-256(b"pathweft/group-snapshot-wire/v2\0" || wire)` before checking the signature. Normal events stay within 520 bytes. Use a general end-to-end transfer mechanism instead if it ships before E-13 and can carry snapshots within all transport limits. E-6 splits packets between adjacent devices and caps fragmented frames on small radios at 4,096 bytes. On its own it cannot carry a maximum-size snapshot. Decided by the owner on 4 December 2026 (D-17).

#### How a phone checks a snapshot against the events it replaces

When a phone holds the previous epoch `k - 1` and receives a `snapshot` `S_k` for `epoch = k`, it validates `S_k` in three steps before accepting it:

1. **Strict decoding (§1).** Check `version == 0x02`, `type == 0x07`, exact byte length with no trailing bytes, `wire <= MAX_SNAPSHOT_WIRE`, `n_parents` in `1..8`, parents strictly ascending bytewise, `n_members` in `1..25`, `members` strictly ascending bytewise by derived `node_id`, at least one admin (`role == 0x01`), valid `seniority_order` (`0..n_admins - 1` in unique order for admins and `0xFF` for members), valid ASCII `name` and `label`s (§1, O8), valid identity v2 public keys ([identity-v2-spec.md](identity-v2-spec.md)), and `epoch == prev_epoch + 1` where every parent of `S_k` is already present, locally ok, and in epoch `k - 1`. Verify `signature` under `author`'s `public_identity` from `anc_prev(S_k)`. Any failure drops `S_k` as malformed (§10).
2. **Authority and trigger check in `anc_prev(S_k)`.** Let `anc_prev(S_k)` be all ancestors of `S_k` inside epoch `k - 1` (including `S_{k-1}` if `k > 1`, or `create` if `k == 1`). Run `RESOLVE(anc_prev(S_k))` to obtain `ACC_prev` and `State_prev`. Confirm:
   - All immediate parents of `S_k` are in `ACC_prev` (so `S_k` does not cite any rejected event);
   - `author(S_k)` is an admin in `State_prev`;
   - `|anc_prev(S_k)| < 992` (respects the restriction-only reserve) and `author(S_k)` has fewer than 255 events in `anc_prev(S_k)` (§1);
   - The snapshot trigger threshold (Q2) is met in `anc_prev(S_k)`.
3. **Exact byte-for-byte state match against `State_prev`.** Compute the expected `prev_epoch_events == |ACC_prev|`, expected `replaced_digest` over `ACC_prev` sorted ascending, expected `name`, and the expected sorted `members` table from `State_prev` (including `public_identity`, `role`, `seniority_order`, `label`, `introduced_by`, and `add_event_id`). Every single byte must match `S_k`. If anything differs, `S_k` is **not locally ok** and is rejected (`conflict: rejected_event { reason: snapshot_mismatch }`).

#### How `RESOLVE` works across a snapshot (preserving strong removal and the compaction invariant)

First, **no cross-epoch parent mixing**: for any non-snapshot event `e`, all of its `parents` must belong to the same epoch, and `epoch(e)` equals that parent epoch. An epoch-`k` event cannot cite both `S_k` and a leftover event from epoch `k - 1`.

Second, `RESOLVE` runs in **two explicit steps** so strong removal (O1) works without creating false deadlock cycles:

- **Step 1 — Grounded evaluation (§4.2) on all held locally ok events (`OK`):**
  - `snapshot` is an admin-only event. A concurrent restricting event (`remove` or `demote`) in epoch `k - 1` whose target is `author(S_k)` **attacks `S_k`** (§4.1). A rogue junior admin cannot escape removal by rushing out a concurrent snapshot.
  - **Rule boundary:** a restricting event in epoch `k - 1` can attack other epoch-`(k - 1)` events and an epoch-`k` `snapshot` itself, **never** directly a non-snapshot event inside epoch `k` (if `S_k` loses, all epoch-`k` events built on `S_k` are automatically rejected by the parent rule anyway).
  - **Competing snapshots:** if two locally ok snapshots `S_{k,a}` and `S_{k,b}` for the same epoch `k` are concurrent (`S_{k,a} || S_{k,b}`), one attacks the other by a deterministic tie-break using these rules in order. The more senior author wins, using `rank(S, author(S))` in each snapshot’s own history. Then prefer the larger `prev_epoch_events`, then the smaller `event_id`. Q3. Decided by the owner on 4 December 2026 (D-17). Because this compares one fixed tuple per snapshot, a cycle between concurrent snapshots is impossible.
  - Run grounded evaluation (§4.2) to produce `ACC_1` and `REJ_1`.
- **Step 2 — Epoch cut (finalize the winning epoch):**
  - Find the highest epoch `k` that has an accepted snapshot `S_k` in `ACC_1`.
  - Any event in `ACC_1` from an earlier epoch `< k` that is **not** in `anc(S_k)` (for example, a concurrent `add`, `leave`, or `remove(other)` that `S_k` had not seen) is excluded from final `ACC` and reported as `conflict: superseded_by_snapshot`.
  - Replay final `ACC` in canonical order (§4.3) starting from `S_k` (if `k >= 1`) or `create` (`k == 0`). An honest app notified of `superseded_by_snapshot` may re-issue the action on top of `S_k` (just like §5 example 3); if a phone's own `leave` was superseded, Pathweft automatically re-issues `leave` citing `S_k` (preserving O4).

**Why two steps instead of one (and the compaction invariant).** Suppose admin A writes `remove(B)` descending from concurrent event `x` (`x -> remove(B)`), and B concurrently writes `S_1`. If "superseded by `S_1`" were an attack edge in Step 1, `S_1` would attack `x`, blocking `remove(B)`, while `remove(B)` attacks `S_1` — a cycle rejecting both! Putting the epoch cut in Step 2 avoids that cycle completely: `x` and `remove(B)` win Step 1 and reject `S_1`. Equally important, not letting epoch-`(k - 1)` restrictions attack epoch-`k` non-snapshot events guarantees the **compaction invariant**: once `S_k` wins, `RESOLVE(epoch_{k-1} ∪ {S_k} ∪ epoch_k)` must yield the same accepted events within epoch `k` and the same member state as `RESOLVE({S_k} ∪ epoch_k)`, given the same winning snapshot. Earlier events can still affect which snapshot wins while the previous epoch is retained.

**Local state preservation across a snapshot.** A phone MUST preserve its local `verified` flag and `key_state` (`accepted` vs `pending`, §8, O6, D-6 A2) for each member across a snapshot. A snapshot never turns a `pending` key change into `accepted` silently.

#### Retaining the previous epoch, pruning, and `GroupHave` across epochs

Creating or accepting `S_k` does **not** immediately delete epoch `k - 1` from disk. Phones keep epoch `k - 1` stored (pruning only older epochs `< k - 1`) so online peers, returning offline peers, and concurrent epoch-`(k - 1)` removals can still verify `S_k` against the history it replaced. The two epochs have room for `1024 + 1024 = 2048` accepted events. Rejected events and the retained create proof also count toward the existing 4096-event storage bound. Delete epoch `k - 1` when the next snapshot, `S_{k+1}`, is accepted and finalized. The signed `create` proof stays available. No clock is needed. Q5. Decided by the owner on 4 December 2026 (D-17).

Once a phone accepts `S_k`, its `GroupHave` summary (`tips`, `count`, `digest`) and group-message `log_tips` (§7) cover **epoch `k` only** (`S_k` and events descending from `S_k`). That makes a newcomer who starts at `S_k` and an old member who still keeps epoch `k - 1` on disk advertise the exact same `tips`, `count`, and `digest`, preventing sync loops. When a peer sends `GroupHave` with older tips from epoch `k - 1`, a phone that still retains epoch `k - 1` sends the missing **bridge events** (the events between the peer's tips and `S_k`'s `parents`) first, then `S_k`, then epoch `k` events.

#### What happens to a member who was offline across a snapshot

- **Newcomer invited after `S_k`:** Same onboarding flow as version 1 (§7, O11, D-6 A2). The inviting admin sends `S_k` (in chunks) and epoch-`k` events. The newcomer verifies the signed `create` proof against the group ID, then checks `S_k`'s decoding and its signature under `author(S_k)`'s key inside `S_k.members`, and replays epoch `k`. The person then accepts or declines in the Pathweft app. A newcomer no longer needs to download up to 1024 old events.
- **Returning offline member — Case 1 (at least one reachable peer still retains epoch `k - 1`):** Catch-up is **automatic and fully verified**. The returning phone sends `GroupHave` with its old epoch-`(k - 1)` tips, receives the missing bridge events plus `S_k` and epoch `k`, verifies `S_k` byte-for-byte against `anc_prev(S_k)`, and jumps cleanly with zero gap and zero extra trust.
- **Returning offline member — Case 2 (offline across two or more snapshots, or no reachable peer holds epoch `k - 1`):** The phone receives `S_k` without the missing bridge events, so it cannot verify `S_k` against the old history. Under [groups.md](groups.md) decisions 3, 5, and 9 and section 7 (`log_gap`), Pathweft **never** silently trusts an unverified jump. The phone checks `S_k`'s decoding, `group_id`, `epoch > local_epoch`, and signature, pauses sending group messages on the new epoch, and reports `log_gap` / `snapshot_unverified`. Pathweft must show the signer’s trust status and the membership differences in the Pathweft app. The person chooses **Accept snapshot** or **Leave group**. The group’s owning app cannot make this choice. Q4. Decided by the owner on 4 December 2026 (D-17).

---

### Not storing events by already-removed authors (closing the §10 flood case — O13)

#### Why the version 1 flood case happened

In version 1 (§10, O13), a removed admin `Eve` can write thousands of **backdated** events (written on purpose with old `parents` links before her removal, so each event has a small past and passes §1's 1024 and 255 caps). Every phone running `RESOLVE` rejects `Eve`'s concurrent events by strong removal (example 1), **but version 1 still stores them** inside the 4096-event disk bound. Once the 4096-event bound fills up, phones drop oldest-arrived rejected events or refuse new events depending on arrival order — the one case where version 1 phones can end up holding different event sets and different states (§10, O13).

#### Definition and four-part non-storage rule

An author `X` is **already removed in the receiver's accepted state (`ACC`)** when:
1. `X` is not in `Members(ACC)`, **and**
2. There is at least one accepted `remove` targeting `X` in `ACC` (with no later accepted `add` restoring `X`).

A member who used `leave` is **not** counted as removed here, because `leave` is not a restricting event (§4.1) and does not attack concurrent events. Also, **accepted historical events** authored by `X` before `remove(X)` (such as an earlier `add` in `anc(remove(X))`) are **never** deleted; they remain part of the verified log.

A version 2 node enforces four rules:

1. **Drop on arrival (with the mutual-duel check below):** When a new event `e` arrives whose `author(e)` is already removed in `ACC`, drop `e` immediately without writing it to the 4096-event store or the 64-event waiting buffer — **unless** it qualifies for the in-memory mutual-duel check below.
2. **Attacked events by a re-added member (and demoted admins, Q8):** If `X = author(e)` was removed earlier and later re-added (so `X` is back in `Members(ACC)`), once `e`'s parents are present, if `e` is immediately attacked by an accepted `remove(X)` in `ACC` (meaning `e` was backdated before the old removal) and `e` does not defeat it, drop `e` without storing it. Apply the same rule to concurrent admin-only events (`add`, `remove`, `promote`, and `demote`) that lose to an accepted demotion. Preserve the seniority check for a competing restriction. Q8. Decided by the owner on 4 December 2026 (D-17).
3. **Purge on newly accepted removal:** Whenever `RESOLVE` newly accepts `remove(X)` into `ACC`, delete from disk every **rejected** event in `REJ` authored by `X` that is attacked by `remove(X)` (and every rejected event descending from those deleted events, keeping the stored DAG parent-closed). Accepted events stay untouched.
4. **Re-check if a removal is reversed (O13):** Whenever `RESOLVE` moves a previously accepted `remove(X)` from `ACC` to `REJ` (`retroactive: true`, §7, §9), `X` is no longer removed. Clear the group’s dropped-event cache (see Q10) and immediately send `GroupHave` (respecting the 10-second per-peer limit in §7) so any events by `X` that were dropped earlier are fetched from peers and re-evaluated.

#### How reversals still work without breaking O1 or three-way cycles

Dropping everything from a removed author blindly would break two rules of section 4:

- **Case 1 — Seniority mutual duel (O1, §4.1, §5 examples 4 to 6b):** Suppose junior admin `A` removed senior admin `X` first (`q = remove(X)` is in `ACC`), and later `X`'s concurrent `e = remove(A)` (or `demote(A)`) arrives. Under O1, `X` is senior and must win! If the phone blindly dropped `e`, it would diverge from phones that received `e` first.
  - **In-memory mutual-duel admission (costs zero disk storage for junk):** When `e` arrives from currently-removed `X` and `e` is a restricting event (`remove` or `demote`) targeting `author(q)` for some accepted `q = remove(X)` in `ACC`:
    1. Check if all `parents(e)` are already stored and in `OK`. If a parent is missing, do **not** put `e` in the waiting buffer (so an attacker cannot fill the 64-event buffer with fake parents); send a rate-limited `GroupHave` instead so any missing events from non-removed authors arrive first.
    2. Test `e` **in memory only** before touching storage: verify `e` is locally ok, concurrent with `q` (`e || q`), strictly more senior (`rank(e, X) < rank(q, author(q))`), and **not** defeated by any other accepted `q' = remove(X)` in `ACC` (for example, if the creator also removed `X`).
    3. If all four checks pass, store `e` and run `RESOLVE`, which reverses `q` and triggers rule 4 (`GroupHave` re-fetch). If any check fails (for example, a removed junior admin flooding fake `remove(senior)` events), drop `e` in memory without storing it. (Note: if `e` cited an unseen event by `X` itself, §4.2 already forms an undecided cycle rejecting both even in version 1.)
- **Case 2 — Removal reversed by a third admin (three-way cycle, §5 example 8, or chain):** Suppose `A`, `B`, `C` remove each other concurrently (`A` removes `B`, `B` removes `C`, `C` removes `A`), and phone `P` receives them in order `remove(B)`, `remove(C)`, `remove(A)`:
  1. `P` accepts `remove(B)` (`B` is now removed).
  2. `remove(C)` (authored by `B`) arrives and is dropped under rule 1.
  3. `remove(A)` (authored by `C`, who is **not** removed!) arrives, is stored, and defeats `remove(B)`.
  4. `remove(B)` leaves `ACC`, so rule 4 fires `GroupHave` immediately. `P` fetches `remove(C)` from `B` or another peer, detects the three-way cycle, rejects all three removals, and converges identically with every other phone.

#### Receiving a restriction when the store is full

If the 4096-event store is full, test an incoming locally valid `remove` or `demote` in memory. If it wins and makes rejected events eligible for removal under the purge rule, free those slots and save the winning restriction. Apply the same purge rule to a winning demotion for rejected concurrent admin-only events. Keep accepted historical events and the parents of retained events. Q9. Decided by the owner on 4 December 2026 (D-17).

#### Worked example: closing the §10 flood case

**Setup.** Group has 20 accepted events (`e_1 .. e_20`). Members are Alice (creator, senior admin), Bob (admin), Eve (junior admin, compromised), and Carol (member). Alice writes `e_21 = remove(Eve)` and Bob writes `e_22 = add(Dave)` citing `e_21`. Compromised Eve generates 5,000 backdated events `f_1 .. f_5000` (each an `add` citing `e_10`, so each has only 10 ancestors and passes the 1024 and 255 caps).

- **In version 1 (§10, O13):**
  - *Post-removal arrival:* Carol receives `e_21` first, then `f_1 .. f_5000`. She stores `f_1 .. f_4075` in `REJ` up to the 4096-event storage cap, then evicts oldest rejected events (which can evict real rejected events needed to detect a cycle) or refuses new events — phones diverge depending on arrival order.
  - *Pre-removal arrival:* If Eve (or colluding senders over time, given §10's 192-events/hour/sender intake cap) delivers 4,076 events `f_1 .. f_4076` **before** `e_21 = remove(Eve)` reaches Carol, all 4,076 sit in `ACC` (not `REJ`, hitting `member_cap` no-ops during replay). When `e_21` arrives, Carol's 4096 store has zero `REJ` events to evict, so Carol refuses `e_21` and never learns Eve was removed.
- **In version 2 (with E-13):**
  - *Post-removal arrival:* Carol receives `e_21`, marks Eve removed, and drops every `f_1 .. f_5000` in memory on arrival. Her disk stays at **21 events** (`22` with `e_22`), and Alice, Bob, and Carol hold the exact same event set.
  - *Pre-removal arrival:* Even if `f_1 .. f_4076` filled Carol's 4096 store first, Carol tests incoming locally ok `remove`/`demote` events (`e_21`) in memory; seeing that accepting `e_21` moves `f_1 .. f_4076` into `REJ`, Carol purges all 4,076 events under rule 3, drops from 4096 back to **21 events**, stores `e_21`, accepts `e_22`, and converges identically with Alice and Bob.

**Remaining limits stated plainly.** First, a compromised **senior** admin still wins duels against junior admins (§10b, O1, O12, S-27), so no junior removal can purge a senior admin's flood. Second, in the pre-removal case, if `e_21 = remove(Eve)` cites a *non-Eve* parent (say `e_20` by Alice) that was refused while Carol's store was already full of `f_1 .. f_4076`, `e_21` must wait for `e_20` (closing even that rare race would require a per-author share inside the 4096 bound, left out here so no existing limit changes).

---

### Staying compatible with version 1 phones

Version 1 uses **strict decoding** (§1, [protocol.md](protocol.md)): any unknown `version` (not `0x01`), unknown `type`, wire size above 520 bytes, or unknown JSON field is dropped as malformed, and 20 malformed events in an hour causes a version 1 phone to ignore that contact for the group for an hour (§10).

#### Compatibility of the non-storage flood rule (O13)

- **Fully compatible on the wire:** Rule O13 adds no new event version, no new event type, and no new message fields. Version 1 and version 2 phones coexist in the same group and use the same rules to resolve the events they hold. The version 1 storage limit can still leave a version 1 phone with gaps.
- **Avoiding mixed-version sync loops.** Keep up to 512 recently dropped 8-byte event ID prefixes in memory per group (4 KiB). The membership `GroupHave` carries full IDs. Compare their prefixes and suppress repeat requests for dropped events advertised in `GroupHave` or referenced by a group message's `log_tips`. If a peer sends only known dropped events, wait until it advertises an unknown tip before asking again. Continue answering peer requests for accepted events. Clear the cache when any removal reverses. Q10. Decided by the owner on 4 December 2026 (D-17).

#### Compatibility of the snapshot rule (O7)

Version 1 phones **cannot** decode `version = 0x02` / `type = 0x07` snapshots, cannot accept events above 520 bytes, and cannot continue past 1024 events from `create`. Three rules keep version 1 phones safe:

1. In version 1 groups, all nodes must emit version 1 membership events, within the 520-byte limit.
2. In new version 2 groups, use version 2 events from creation. Send version 2 events and snapshot chunks only after the peer advertises version 2 support via the authenticated `GroupHave.version_hint`. An invite may exchange that hint with the intended contact before sending version 2 events.
3. Snapshots are allowed only in new version 2 groups. E-7 must ship the additive `version_hint` field in `GroupHave` (§7). This lets a later design check version support before upgrading a version 1 group. Q7. Decided by the owner on 4 December 2026 (D-17).

---

### Required checks before implementation (later)

These checks apply when E-13 is scheduled for implementation (none are run for this design):

1. **Compaction invariant and resolution model/property tests:** Extend the Python reference and Rust property tests to compare the active epoch’s accepted events and member state before and after pruning, given the same winning snapshot, across random concurrent histories, multi-epoch seniority preservation (O1), concurrent `remove(author(S))` beating a snapshot, competing snapshot tie-breaks, `superseded_by_snapshot` reporting, automatic `leave` re-issue (O4), and local `key_state: pending` preservation (O6).
2. **Exact wire and chunk bounds:** Known-answer byte test for a worst-case 25-member snapshot (4,550 bytes) and its chunks inside `Secure` (4,096-byte inner bound), 16 KiB mailbox deposits, and `redelivery` wrappers.
3. **Offline catch-up:** Returning offline peer with a reachable peer holding epoch `k - 1` (automatic verified jump) vs no reachable peer holding epoch `k - 1` (`log_gap` / `snapshot_unverified`, never silent).
4. **Flood convergence and reversal:** 5,000 backdated events by a removed admin (post-removal and pre-removal arrival), junior removed admin flooding fake `remove(senior)` (all dropped with zero disk growth), senior removed admin's valid concurrent `remove(junior)` (accepted and reverses removal), and three-way cycle reversal triggering `GroupHave` re-fetch and converging identically.
5. **Mixed version 1 / version 2 interoperability:** Version 2 peer emits zero `version = 0x02` or chunk payloads to a version 1 peer (zero malformed penalties), and a version 1 peer holding rejected flood events triggers no `GroupHave` loop.

---

### Decisions (E-13)

- **Q1.** One current admin signs a snapshot.
- **Q2.** Allow a snapshot at 768 epoch events or 200 by a current admin. Keep positions 992 to 1023 for removal, demotion and leave.
- **Q3.** Prefer the more senior author, then the larger replaced-event count, then the smaller event ID.
- **Q4.** Pause for Pathweft-app confirmation when the old history cannot be verified.
- **Q5.** Keep the previous epoch until the next snapshot is accepted and finalized.
- **Q6.** Use snapshot chunks of up to 1,024 bytes within a 4,608-byte snapshot limit unless a suitable general transfer ships first.
- **Q7.** Use snapshots only in new version 2 groups. E-7 adds the version hint for future upgrades.
- **Q8.** Drop events by removed authors and concurrent admin-only events that lose to a demotion.
- **Q9.** Test incoming removals and demotions in memory when full and purge eligible rejected events to make room.
- **Q10.** Cache up to 512 dropped 8-byte prefixes per group in memory and clear the cache on a reversed removal.
