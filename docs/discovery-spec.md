# Discovery step 1 — technical specification

**What this is.** The technical spec of local, on-demand route discovery over existing links, private by default; plain-language decisions are in [discovery](discovery.md). Implemented; sealed `hop` frames hide sender and recipient from relays.

**Status, 22 Nov 2026 (neighbours on the local network built 17 Dec).** Step 1 (implemented 18 Nov) is tested on desktop loopback, between Android 17 and desktop nodes on emulator links, and through both phone Bluetooth relays (zero-route discovery through a phone passed 22 Nov). **Neighbours on the local network** (E-18 step 1, [below](#neighbours-on-the-local-network-e-18-step-1-17-december-2026)) are built and tested on loopback multicast in one process and between two desktop processes; not yet on two real phones or two computers on one Wi-Fi. Not built: public-infrastructure announcements, the private directory, relay credit (PENDING E-18). Link codes do not rotate on a timer (owner decision D-8, 1 Dec 2026; [discovery decision 8](discovery.md)). See [Tests and evidence](#tests-and-evidence) and the internal task list.

## Goal and scope

A node can send to a pinned contact **without any configured route**, as long as some chain of Pathweft links connects them. Relays on a discovered path learn no node IDs, keys or message IDs; they see only a label, sizes and timing.

In scope:
- Neighbour learning over **explicitly listed discovery links** (see below).
- On-demand route requests and replies, path labels, route caching, failure handling.
- A crude link cost.
- Backwards compatibility with existing builds, frames and manually configured routes.

Deferred (later steps):
- Public-infrastructure announcements and the backbone; the private directory (DHT).
- Relay credit (the accounting layer is noted below but not built).

Both are PENDING E-18 (owner decisions D-8, 1 Dec 2026: public relays are dedicated devices trusted only by a saved key; the directory needs an answer for devices without a clock, such as the Pi Zero). The first later step, neighbours on the local network, is built ([below](#neighbours-on-the-local-network-e-18-step-1-17-december-2026)).

## Design rules (from review)

1. **No stable identifiers in flooded frames.** A route request reaches strangers off the path, so it carries neither the requester's nor the target's node ID or public key.
2. **No clocks.** Devices may be offline with drifting clocks (a Pi Zero has no battery-backed clock). On-demand discovery uses a fresh random nonce per request, not time rotation. Time rotation is kept for later beacons and the directory.
3. **Answer only pinned contacts; silence otherwise.** A target replies only if the requester proves it is one of the target's pinned contacts. Anyone else, including someone who once saw the target's card but is not pinned, gets no reply, which is indistinguishable from the target being absent.
4. **Pure core, I/O at the edge.** The protocol is a state machine in `pathweft-core` (no sockets, explicit time input). The node feeds it frames and timer ticks and performs the sends it asks for.

## Opt-in discovery links

Discovery is **off unless configured**. A node's configuration (desktop `Config` and Android settings) gains an optional `links` list, empty by default, so existing saved settings on the phones and the Pi load unchanged and no new frame is ever sent unless a link is listed:

```json
"links": [ {"address": "127.0.0.1:47101", "kind": "ble"}, {"address": "192.168.1.20:39000", "kind": "lan"} ]
```

`kind` (`lan`, `direct_wifi`, `ble`, or `other`) sets the link cost. A node only sends `hello` and discovery frames over listed links, so existing tests, demo scripts and peers running older builds see exactly today's traffic. Neighbours are learned only through listed links: a node that receives a `hello` but has no listed link back to the sender cannot answer it and ignores it.

## Frames

Today a network frame is a bare `Envelope` JSON object (with `version`, `id`, …). New frames are JSON objects with a top-level `"frame"` field, which no envelope has. A receiver that sees `"frame"` parses a new frame; otherwise it parses a legacy envelope exactly as today. Old builds reject new frames as invalid (counted, no other effect), so mixed networks keep their manual routes.

All new frames are small: at most 2 KiB except `hop`, which carries a sealed envelope within the existing 32 KiB frame bound. With identity v2 the sealed part of `route_request` is 206 bytes (64-byte identity + 8-byte counter + 86-byte auth box + 48 bytes of sealed-box overhead; the bound is 512) and a whole `route_request` frame is about 616 bytes, so the 2 KiB bound is unchanged (a test asserts both).

| Frame | Fields | Purpose |
|---|---|---|
| `hello` | `link` (16 random bytes, per outgoing link), `heard` (≤ 16 values of 16 bytes: echoes and, on protected Bluetooth links, same-neighbour entries, see below), `powered` (bool) | Neighbour and link binding |
| `route_request` | `req` (16 random bytes), `link`, `tag` (16 bytes), `sealed` (anonymous sealed box), `hops_left`, `cost`, `powered_path` | Find a contact |
| `route_reply` | `req`, `link`, `label` (16 random bytes), `cost`, `proof` | Path found |
| `route_error` | `link`, `label` | Path broken |
| `hop` | `link`, `label`, `dir` (`toward_target` / `toward_requester`), `sealed` (base64) | Carry a sealed envelope along a path; relays cannot read it |

## Neighbour and link binding

Each node sends `hello` over every listed link when it starts and then every 30 s, with a fresh random `link` code per link (rotated on reconnect; never the node ID). For each code `x` received in the last 90 s, `heard` contains the echo `SHA-256("pathweft/heard/v1" ‖ x ‖ own_code)[0..16]`, bound to the sender's own code so one neighbour cannot copy another's hello to impersonate it. The heard list keeps 16 codes; when it is full, the oldest code that is **not** a bound neighbour is dropped first, so a flood of hellos from strangers (who can never bind) cannot push real neighbours out (decided 23 Nov 2026, discovery review D-2).

When node A receives a `hello` with code `b` whose `heard` list contains `SHA-256(prefix ‖ a ‖ b)[0..16]`, where `a` is A's code on listed link P, A binds **incoming code `b` → outgoing link P**. Every later frame from B carries B's current `link` code, so A knows which port leads back. When the transport identifies the arrival link, its code must be among the echoes. A Protected TCP connection accepted by the node identifies a link when exactly one listed TCP target has the connection's peer IP. Bindings expire after 90 s without a `hello`.

### One Bluetooth link per neighbour (E-40, 16 December 2026)

Two phones that dial each other have two links, and a phone that changed its Bluetooth address is dialled once more. Each link takes one of the four seats on both phones, so a third phone might find no seat. Neither the radio nor the anonymous handshake shows that both links lead to the same neighbour. The greetings do.

On a protected Bluetooth link L, a node adds to `heard` one entry for each of its other protected Bluetooth links M, those it already knows as second links first and then the newest. There are at most as many as the codes leave free of the 16 entries of `heard`, and always room for 4 (E-100; before that, at most 4): `SHA-256("pathweft/same-neighbour/v1" ‖ code ‖ binding(L) ‖ binding(M))[0..16]`. `code` is the neighbour's link code on M, and `binding` is the hash of a link's handshake ([protected links](protected-links-spec.md), section 11). It says: "I am the other end of M, too." The neighbour on L computes the same value from its own code on M. If it finds it, both links lead to the same node.

- **Nobody else can make the entry.** Only the two ends of M know the code, because it is sent only inside M. And nobody can pass it on: the two handshakes make it useless on any other link. So a neighbour cannot get a link to somebody else closed. (A device that carries all the bytes of a link between two nodes, like a longer cable, is not noticed. Then the link really does lead to that node.)
- **Both sides keep the same link:** the one that opened first. Two links that opened within 5 seconds count as opened together, because the two sides may not agree on the order. Then the one with the smaller `binding` stays.
- **Nothing gets lost.** A side that finds out greets the neighbour on all these links at once, and from then on uses only the one that stays: bindings, labels and running searches move there. Its greeting gets there first, so the neighbour has done the same before anything else arrives. Nobody searches again. A second link to a neighbour does not count as a new neighbour.
- **One side closes the others.** It is the side that dialled the link with the smallest `binding`; both know that. A greeting that arrives proves only one direction of the link that stays, so before closing anything it asks on that link (see the next section), and closes the others one second after the answer. If the link that stays ends first, nothing is closed and the paths move again.
- **At most four closings in five minutes for one link that stays.** An adapter that dials again at once, as the one for computers does today, then keeps its second link, because a new link each second would cost more.
- **Older versions** ignore the entries and send none. Both links then stay, as before.

The entries use room in `heard`. If it gets too small, codes of strangers are left out first.

### Bluetooth links that fall silent (25 December 2026)

A radio stack can stop carrying one direction of a link without closing it. Nothing below notices: a write "works" while the buffer takes the bytes, and reading has no limit. So each node watches its protected Bluetooth links (a handshake and `kind` `ble`; no other link):

- **A question** is a greeting that echoes the neighbour's code on this link in any case, followed by a `hop` on a random label. Every version answers a `hop` on a label it does not know with `route_error`, from the receive path and without a timer of its own. So a question also reaches a neighbour whose phone sleeps.
- **Quiet link.** A neighbour that has greeted on a link does so every 30 s. After 65 s without anything from it the node asks, again every 15 s, and closes the link at 110 s. A neighbour that never greeted (discovery off) is left alone.
- **Not heard.** A neighbour echoes our code for 90 s after it last got it. Greetings that arrive without the echo mean that we are not heard: the node asks after 15 s, and closes the link with such a greeting 180 s or more after the first one. An echo or an answer clears this. A greeting with all 16 entries proves nothing, because the echo may have been cut off.
- **Time.** These times are the engine's: it stands still while a processor sleeps, so sleep is not silence. A gap of more than 5 s in which the engine was not run (a stopped process) is taken out as well.
- **After closing** the adapter sees an ordinary end and the dial policy dials again as after any link.

No frame or field is new. An earlier version neighbour closes nothing and asks nothing, but it echoes and answers, so each new end finds its own dead direction. Not covered: a link that carried nothing towards us from the start (no greeting ever arrived) is closed only by the other end. A sleeping neighbour answers only if its `route_error` budget refills (10 a second of its awake time, up to 20). Nothing here has run on a real phone.

## Finding a contact

Requester R wants a path to pinned contact T (public identity `T_pk`: 64 bytes, X25519 half then Ed25519 half; identity v2):

1. R picks a random `req`, computes `tag = SHA-256("pathweft/route-request/v1" ‖ T_pk ‖ req)[0..16]` over all 64 bytes of `T_pk`.
2. `sealed` = libsodium `crypto_box_seal` (anonymous sealed box) to the X25519 half of `T_pk`, containing R's whole 64-byte public identity (validated like any parsed key), a **counter**, and `auth = crypto_box(R → T, "pathweft/route-auth/v1" ‖ req ‖ counter)`. The counter is per contact, persisted by R and strictly increasing; T persists the highest counter seen from each contact and treats anything not higher as a replay (silence). This gives replay protection without clocks. R saves a counter up to 64 ahead of the one in use (`COUNTER_STEP`, E-61, 20 December 2026), so a search saves the counter file only once in 64 searches; after a restart R goes on above the saved value, so it never reuses a counter. Until the node confirms a save, every search asks for it again, and a request whose save failed is not sent.
3. R sends `route_request` to all bound neighbours with `hops_left` chosen at random from 6–8 and `cost` at random from 0–2, so a first-hop neighbour cannot be sure its neighbour is the requester.

Each relay:
- **Drops** if relaying is off (it still answers requests aimed at itself), if `hops_left = 0`, if the neighbour exceeds its request rate (10 per second, burst 20), or if the frame is malformed.
- **Checks whether it is the target:** `tag == SHA-256(prefix ‖ own_pk ‖ req)[0..16]` (`own_pk` is the full 64 bytes).
- **Otherwise forwards** to every other bound neighbour, adding the incoming link's cost and decrementing `hops_left`. It remembers `req → incoming link` in a dedicated request cache (1024 entries, 60 s, separate from the message-ID cache). When the cache is full, a new request makes room by dropping the oldest entry of the neighbour holding the most places; that neighbour cannot push out its own entries, and the node's own requests are never dropped (decided 23 Nov 2026, discovery review D-4). It forwards a later copy of the same `req` only if its cost is lower than every copy it already forwarded, at most 3 copies per `req`.

Target T:
- With relaying on, **forwards the request exactly as a relay would** (first copy, then better-cost copies up to 3), so its neighbours cannot tell from its silence that it is the one sought (decided 23 Nov 2026, discovery review D-1). With relaying off it forwards nothing, like any node.
- Opens `sealed`; checks the enclosed public key is a **pinned contact**, that `auth` authenticates under that pair, and that the counter is fresh. If not, **silence**.
- Waits 300 ms for other copies, then replies once along the cheapest copy's reverse link: a random path `label` and `proof = crypto_box(T → R, "pathweft/route-proof/v1" ‖ req ‖ label ‖ cost)`. The purpose strings keep these boxes distinct from each other and from message envelopes (`pathweft/box/v1`), even though they use the same key pair.

Each relay installs a label **only for a `req` it has pending, only once per `req`, and at most 32 labels per neighbour**, so one neighbour cannot fill the table. Passing the reply back, it installs: **toward target** = the link the reply came from, **toward requester** = the link the request came from (labels: at most 256, 10 min idle lifetime, refreshed by traffic). R verifies `proof` with T's pinned key, so a relay cannot forge a path or redirect R to itself. R maps **destination T → label**; T maps **requester R → label**.

**One label to send on, one spare (E-51, 16 December 2026).** An endpoint sends to a contact on the label it got last. The label before it stays open for what that contact sends. This matters when two contacts look for each other at the same moment, as they do when a new link comes up between them. Each one answers the other and maps its own new label. Then the answer to its own request arrives, and it maps that label instead. Both answers cross, so each of them now sends on the label that the other one had mapped before. Until this change the old label was closed at once: both got `route_error`, both started over at the same time, and the answers could cross again, for minutes. There is at most one spare per contact. A spare closes when the next label arrives, when its link ends or after 10 minutes without traffic.

**When the label places fill up (E-61).** A spare gives way first: one that never carried anything before one that did. A new path of our own to a contact first closes that contact's spare, as it would anyway, but only when that alone makes the room. Then, for a new path of our own only, the oldest of our paths that never carried anything gives way, through the same neighbour. A label passed on for others takes only the place of a spare. If the neighbour is full, only a label through that neighbour can help; if only the whole table is full, a spare through any neighbour can. A path that never carried anything is not counted as lost on the Network screen when it ends, for whatever reason. A path counts as used from the first message or datagram sent or accepted on it, even in the same millisecond it opened. We keep paths for other people. We also keep our answer while waiting for the other person's answer and both labels when the answers cross. If nothing can give way, the new path waits for another search. Nothing changes on the wire.

## Sending along a path

Endpoints send `hop {label, dir, sealed}`. `sealed` is libsodium `crypto_box_seal` to the X25519 half of the **destination endpoint's public identity** (the requester knows the target's pinned key; the target learned the requester's key from the request). Its plaintext is the purpose string `pathweft/hop/v1` followed by the unchanged, end-to-end-authenticated envelope's JSON bytes. On the wire `sealed` is base64: hex would double it, and a maximum-size redelivery (an envelope nested in an envelope) would then exceed the 32 KiB frame bound. The codec is a small strict base64 in `discovery.rs`; no dependency was added.

Relays forward by label and direction only. They never open, parse or log the sealed bytes; only the frame length is checked (at most 24,000 bytes, `MAX_SEALED_HOP_BYTES`, before anything else). The receiving endpoint checks the label, direction and arrival link as before, then opens the box, checks the purpose string, parses and validates the envelope, and checks `envelope.destination` is its own ID before delivering it. A box sealed to another key, with another purpose string, with an inner destination that is not this node, or that is too long, is dropped silently. Duplicate rejection, hop budget, opt-out and decryption of the message then work as today. Receipts, receipt requests and redeliveries go back with `dir = toward_requester`.

**Hop limits (24 Nov 2026, E-5).** Each label keeps a token bucket per direction: 100 `hop` frames a second, burst 200. A frame is charged after the arrival checks (the expected neighbour and direction) and before it is forwarded or its box is opened; a frame over the limit is dropped and does not keep the label alive. The bucket is per label, not per neighbour, so a flood on one path cannot starve other paths that share the same link. A `hop` frame on an unknown label is answered with `route_error` at most 10 times a second per neighbour (burst 20), separately from the request budget. Node `status` counts the dropped frames in `discovery.hops_rate_limited`. The highest honest rate measured on one label was about 40 frames a second (a loopback mailbox backlog), in bursts of at most 3. The wire format is unchanged.

Measured sizes (a maximum 512-byte text of 4-byte characters; JSON frame): the text envelope is about 3.2 KB and its hop frame about 4.5 KB; the redelivery wrapping it is about 12.9 KB and its hop frame about 17.4 KB. The worst valid envelope (4,112-byte ciphertext, all three-digit values) is about 17 KB, about 23 KB as a frame, inside 32 KiB. A test builds the largest text and redelivery envelopes and asserts the hop frames fit.

If a relay cannot pass a `hop` on (connect or write failure, label unknown), it drops the label and sends `route_error` back toward the sender. Endpoints invalidate the label and rediscover. A relay that silently drops is detected end to end by the existing receipt timeout and recovery.

## Integration with sending

- **Manual routes win.** If a configured or `route`-command next hop exists for the destination, it is used exactly as today. Discovery is only tried when there is none and the destination is a pinned contact.
- **One discovery per destination at a time,** with backoff 1, 2, 4, 8, 16, 30 s after failures, so 64 queued outbox entries cannot become 64 floods.
- **A new neighbour ends these pauses (E-56, 16 December 2026).** It may be the way to a contact, or the contact itself. Searches that failed may start again at once, and running ones start again, because the neighbour has not seen them. The node then searches for the contacts that something waits for, at most 8, those who have waited longest first. This happens at most 3 times in 15 seconds, so a link that comes and goes cannot make a node flood. The regular greeting of a neighbour that stays does not count.
- **Frames leave in the order in which they were decided (E-58, 16 December 2026).** On a protected link that is open, a frame gets its place in the link's queue before the node does anything else with the decision. Until then the first message on a new path could overtake the `route_reply` that tells the neighbour about it. The neighbour did not know the label, dropped the message and answered `route_error`, and the message waited for its next try.
- `send` waits for discovery within its existing timeout. The outbox worker, receipt queries and redelivery treat "discovering" like a temporarily unreachable next hop and use their existing schedules. When a path to a contact is found, what waits for that contact goes out at once instead (E-56), at most every 5 seconds per contact.

## For a screen about the network (D-56, 16 December 2026)

One control request tells a screen everything about the network: `{"command":"network","watching":true}`. People come in ID order, up to 100 at a time. If the reply has `next_after`, send it back as `after`. The next page starts with the first ID greater than that one, even if that person has gone. Someone added earlier in the list appears on the next refresh. Older callers can still use `next_start` and `start`, which count rows and can miss or repeat a person if the list changes.

- **`people`**: every contact that is not blocked. `path` says over which kind of link it starts, how many links it has (`hops`, the fewest and the most that are possible) and since when there is one without a gap. A route that was set by hand is `{"over":"fixed"}`. `looking` is there while the first search since the screen opened runs, `waiting` counts the person's own messages that wait, and `reached_ms` is when the contact last proved to be there: they answered a search, looked for us, or anything else came from them (not what was fetched from a mailbox).
- **`lately`**: the last 50 events, newest first, only in memory: a path found or lost, a text of the person confirmed (not keys and other things that nobody wrote), packets passed on, a link opened or closed. No text, no message ID, and for packets that were passed on not even for whom. A path that was dropped because nobody used it is not "lost".
- **`since_ms`**, **`passed_on`**, **`relay`**, **`finds_paths`**.

**Local map (D-73).** Only the full view includes `links`, one row per open discovery link. Each row gives a process-local numeric `key`, `over`, optional Direct Wi-Fi `transport` and whether a neighbour is bound (`neighbour`). Optional `same` points to an older open link of the same kind to that neighbour. Optional `contact` identifies only a confirmed, pinned, unblocked contact. Discovered paths in either view include `path.link` for the first link. Fixed routes omit it. Links can close between snapshots, so a missing match is normal.

**Movement (D-101, step 3).** Only the full `network` reply (`contact` absent) includes `moves`. It is held in memory only, with at most 20 rows, newest first. Each row is `{at_ms, contact, dir, over, test}`, where `dir` is `"out"` or `"in"`; `over` is `"bluetooth"`, `"lan"`, `"direct_wifi"`, `"internet"`, `"other"`, `"fixed"` or `"mailbox"` (omitted when the way is not known); and `test` is `true` only for the reserved delivery-check channel. Rows never include message IDs, receipt IDs, message text or group content, and blocked and removed contacts are filtered out at read time. A move is recorded once per personal or delivery-check text where it first leaves locally, where an internet relay first accepts it, and where its receipt is accepted (repeats and duplicate receipts add no second row). Locally, an `"out"` row is written when the bytes are handed over on an open connection, so a write that fails after a good connection can still show as left (a failed connect does not). Test-message resends after a restart do not record `"out"`, because delivery-check leave times are held in memory only. Over the internet, an `"out"` row is written only when the first relay accepts a message in its saved schedule; if a generation or relay-list change (or re-encryption) rebuilds the schedule across a restart while the message is still undelivered, a later relay acceptance can record `"out"` once more. After a restart, a text that an internet relay had already accepted can also show a second `"out"` row if the contact later comes near and it leaves over a nearby path. Group messages, third-party app messages and control entries (`hello`, `reset`, contact-mailbox updates) are omitted. Order and the 20-row cap follow insertion order, so a backwards wall clock cannot break them.

**One person (D-56 step 2).** The chat and the page of one person ask `{"command":"network","contact":ID,"watching":true}`. The reply is the same, but `people` holds only that person's row: none for a blocked person or somebody who is no contact, and then nobody is looked for either.

**Whom the node looks for.** Normally only for those that something waits for. So a friend in the same room would have no path on the screen. While requests with `watching` come in (the last one at most 15 seconds ago), the node also looks for every contact without a path: one search every 250 ms at most, each contact once a minute, and all of them again when a new neighbour appears. The pauses after failed searches stay. When the screen closes, this stops, and when it opens again, everything begins anew. While such requests come for one person only (their chat or their page is open), the node looks for that person by the same rules and for nobody else; for that person it begins anew when the chat or page opens again after 15 seconds without a request.

**A path counts on the screen only with a sign of life in the last 10 minutes,** by the clock on the wall. The devices on the way drop an unused path after that time. A phone's other timers stand still while it sleeps, so it may still have the path, and nobody told it when the contact left. Somebody who was quiet for longer is shown without a path and looked for, and after 8 minutes already, so that the row need not change. `State::whom_to_look_for` is the only place that decides it, because the owner wants to change it later ([D-57](discovery.md#a-path-to-everyone-always-d-57)).

**How long a path is.** Who asked for a path knows what its request started with (0 to 2, at random) and takes it off the cost in the answer. The rest is the sum of its links and relays (see Cost), and the shortest path that costs as much is shown. A longer path over cheaper links could cost the same, and a relay could lie, so this is an estimate. The other end of the path does not know the start, so it knows the length only roughly. While its own screen is open it searches once itself, also when there is a path already (`Input::Look`). Then both know it. Phones say that they run on a battery (`powered` is off by default on Android), otherwise a path through four phones would cost as much as one through three.

**A late answer counts.** A search waits 3 seconds for an answer, but the contact sends on the new label from the moment of its answer. So the node remembers its requests for 60 seconds, as the devices on the way do, and takes a path from an answer that comes after the search has ended or begun anew. Otherwise a question about a path that works could break it. An answer to an older request than the last one that was answered does not count: the contact has left that label.

**When a contact was last reached** is saved in `<control>.reached.json`, at most once a minute and when the node stops. It is only a hint for the person. A file that cannot be read is deleted and does not keep the node from starting.

**Who of a group is in reach (D-56 step 2).** A chat of a group shows one dot per member. `{"command":"group_reach","group":ID}` answers `{"total":2,"in_reach":1,"members":[{"id":…,"contact":true,"in_reach":true,"over":"bluetooth"},{"id":…,"contact":false,"in_reach":false}]}`: every current member of a group this node keeps except the person, and whether each is in reach now. A group the node does not keep is refused with `unknown group`. Nobody is looked for because of it.

- **A contact** is in reach by the rule of the Network screen: a route set by hand (`over` is `fixed`), or a path that was found and gave a sign of life in the last 10 minutes (`over` is the kind of its first link, `bluetooth`, `lan` or `other`).
- **A member who is no contact** (group-only, see [groups node](groups-node.md)) is in reach while the person has set a route for them in this group (`group route`) and a link that is open now carries their proof of this group. That is the only way the node sends such a member anything. `over` is then `fixed`, because the route was set by hand. A proof lives in memory only, so after a restart such a member is out of reach until the link is proven again.
- **A blocked member** is never in reach, although the person's own group copies still go to them (D-42).
- `over` is there only for a member in reach.

It is a request of the owner. No app can name it: neither the desktop app socket nor Android's provider or built-in chat take it (the app operations have no such command).

## Cost (crude, unauthenticated)

Link cost: LAN/TCP 1, Direct Wi-Fi (`direct_wifi`, E-79) 2, Bluetooth (`ble`) 4, unknown (`other`) 4; +2 for each relay not on mains power (`powered` false). Path cost is the sum. Relays could lie about cost; this is accepted for step 1 and stated in the docs. The best-path policy (reliable first, plugged-in preferred) is approximated by this metric; per-message preferences come later. LAN, Direct Wi-Fi and Bluetooth can bind independently. The target's cheapest-copy rule prefers same-router Wi-Fi (`lan`, cost 1) first, then Direct Wi-Fi (`direct_wifi`, cost 2), then Bluetooth (`ble`, cost 4) (E-18, E-79).

## Who learns what

The map fields `links`, `path.link` and `moves` stay on the owner’s local control socket. They reveal nothing on the network.

| Observer | Learns | Does not learn |
|---|---|---|
| Off-path listener or stranger relay that only sees a route request | That some request with a random tag passed by, its rough hop count and cost | Who is asking, who is sought; cannot link two requests for the same person (fresh nonce each time) |
| The requester's direct neighbour | That its neighbour **may** be the requester (randomised starting hop count and cost blur this, but do not hide it reliably). Since D-56 also roughly how many contacts are looked for in a row while the requester's Network screen is open, and a single search about once a minute while a chat or a person's page is open and that person has no certain path. Devices further away see the same series | Who is sought |
| The target's direct neighbour | From the reply's low cost, that its neighbour may be the target | Who is asking |
| Someone holding T's public key (e.g. saw T's card) but **not** pinned by T | Can compute whether a passing request targets T; if on the path, can see T answer a real contact's request | Gets **no reply** to its own or replayed requests, and a target forwards requests like any relay (fixed 23 Nov, review D-1), so it cannot actively probe whether T is present; cannot learn who is asking |
| An ex-contact still pinned by T | Can locate T by asking (the reply proves presence) | — remove them from contacts to stop this |
| A contact | That we are there, whenever we look for them. Since D-56 that is also when our Network screen opens, and when their chat or their page is open on our phone, not only when we write to them. From the counter in our request also how often we looked for them since they last heard from us, and from a jump of up to 64 that our network started again in between (also a stop and start, or a change of settings) | Whom else we look for |
| A direct neighbour on a protected Bluetooth link | How many codes we have heard lately (the length of `heard`), and since E-40 also how many other protected Bluetooth links we have (up to 4, or more when `heard` has room, E-100) | To whom they lead, or whether two of its own contacts are among them |
| On-path relay carrying `hop` frames | A label, frame sizes and timing, and which side started the exchange (from `dir`). It can link all of one pair's messages that use the same label during the label's lifetime. Relays cannot spot repeats; they pass at most 100 hop frames a second per label and direction (burst 200) | Sender and recipient node IDs, public keys, message IDs, receipts versus texts, contents (all inside the sealed box) |
| On-path relay on a **manually configured** route | Both node IDs and message IDs: manual routes still send plain envelopes | Message contents |
| Radio observer | Pathweft-level codes rotate per link and per request, but **Mac and Linux advertise from fixed Bluetooth addresses**, so anonymity holds at the Pathweft level only on those | — |
| Anybody on the same Wi-Fi or LAN (E-18) | That a Pathweft node listens at an address and port, and when it announces; after the handshake, what any neighbour learns (greetings with random codes) | Names, keys, node IDs, contacts; whose device it is ([details](#neighbours-on-the-local-network-e-18-step-1-17-december-2026)) |

Sizes and timing can still hint at what a message is (a receipt is small, a text may be larger), and a relay seeing the same label from both neighbours knows a conversation exists between two unknown parties.

## Known limits

- A node that loses its counter file but keeps its identity is ignored by its contacts until its counter passes the value they stored. Its contacts asking first does restore reachability (checked in code and covered by a test): a contact that has lost nothing sends a request with its own counter, the node, which no longer remembers any counter for that contact, accepts it and installs a path, and both sides can then send over that path. This lasts only while the path label lives (10 minutes idle). Afterwards the node's own requests are ignored again, and requests it forgot the history of could be replayed once, until its counter file is rebuilt.
- Hop frames are limited per label (above), so a neighbour with several labels through a relay can send that many times the per-label rate. Cost values are unauthenticated, and manual routes expose both IDs (above).
- Frames are matched to neighbours by their code, not the connection they arrived on (discovery review D-3). Whoever sniffs a neighbour's code on unprotected (legacy) LAN or Bluetooth traffic can act as that neighbour. Protected Links encrypt the codes; the owner decided on 23 Nov 2026 to leave this as a known limit until legacy mode is removed in Phase 5 (PENDING S-13).
- Two links to the same neighbour are recognised and deduplicated within each protected adapter kind (`ble` with `ble`, `direct_wifi` with `direct_wifi`). Links over `lan`, `direct_wifi`, and `ble` to the same neighbour stay open independently, and the target's cheapest-copy rule prefers `lan` (1), then `direct_wifi` (2), then `ble` (4) (E-18, E-79).
- Neighbours on the local network have their own limits ([E-18](#neighbours-on-the-local-network-e-18-step-1-17-december-2026)): multicast filtered by some access points, about a minute until a phone that left the Wi-Fi silently is dropped, a phone's own hotspot, mobile data as the default network.
- During a sustained hello flood, a brand-new neighbour may need several hello rounds to bind (bound neighbours are kept; see above).

## Bounds summary

Discovery only over listed links (and links found on the named local network: at most 8 total and 2 per IP, one new every 2 s, burst 4; announcements every 20–22 s, at most every 2 s; 20 datagrams a second looked at, burst 40; gone after 65 s unheard, or after 30 s unbound with a failed connection followed by a 5-minute cooldown; while announced 1 new inbound connection a second per address, burst 8); request cache 1024 entries / 60 s; labels 256 / 10 min idle, 32 per neighbour, at most one spare per contact; request rate 10/s per neighbour (burst 20); `hop` frames 100/s per label and direction (burst 200); `route_error` answers to unknown labels 10/s per neighbour (burst 20); `hops_left` ≤ 8; ≤ 3 forwarded copies per request; hello every 30 s, bindings 90 s; ≤ 4 same-neighbour entries per hello, ≤ 4 closed second links in 5 minutes for one link that stays; a silent Bluetooth link asked after 65 s and closed after 110 s, one without our echo 180 s after the first such greeting; discovery backoff up to 30 s; one discovery per destination.

## Tests and evidence

- **Core state machine** (`pathweft-core/src/discovery.rs`): 17 simulation tests with virtual time cover a line of four nodes, cheaper-of-two paths, partition and heal, relay off, a relay dropping `hop` frames, request flooding and the rate limit, unpinned requester (silence), replayed request, forged reply, hello copying, a fake reply racing the genuine one, binding expiry and backoff. Four more (24 Nov 2026, E-5) cover the hop limits: a flood on one path is bounded while another path through the same relay still delivers, an honest burst of 64 messages each way passes with no drops, an endpoint opens at most the burst at once, and unknown-label errors are bounded and separate from the request budget. A rate-limited reply hello is now owed and sent as soon as the 1 s limit allows; `scripts/discovery_demo.py` (three processes started back to back, zero routes) passed 5/5 with the fix and failed 3/3 without it.
- **Node** (`pathweft-node`): opt-in `links` and `powered` config (Android settings too; old saved settings still load); legacy and discovery frames share a listener; counters in a private `<control>.discovery.json`; discovered paths are used only without a manual route, for send, outbox, receipts and recovery; `status` shows a `discovery` summary.
- **Hardware and emulator:** between Android 17 and desktop nodes on emulator links, and over both phone BLE relays (zero-route discovery through a phone passed 22 Nov). Details in Android BLE and the device checklist.
- **Deviations from the original plan:** discovered paths do not use the envelope hop budget (labels are bounded paths of at most 8 hops); a queued message's first discovery counts toward its retry backoff.

## Enabling discovery and live links (switch step)

- `Config` and Android `Settings` gain `discovery: bool` (serde default `false`, so old saved settings still load). The discovery runtime starts when `discovery` is true **or** `links` is non-empty. With both off nothing changes: no runtime, no timers, no state file, no new traffic.
- Two control requests change the link set on a running node: `{"command":"link_up","address":"127.0.0.1:47101","kind":"ble"}` and `{"command":"link_down","address":"127.0.0.1:47101"}`. `link_up` reuses the link id when the address is already listed (and updates its kind), otherwise allocates a new id, then feeds `Input::LinkUp`, so the first hello is sent immediately. `link_down` removes the entry and feeds `Input::LinkDown`; an unknown address is a harmless no-op. Both are refused with "discovery is not enabled on this node" when the runtime is absent. `link_up` also refuses port 0 and more than 16 live plus static links. Live links are in memory only and are not written to the config.
- CLI: `pathweft link up --socket S --address A --kind lan|direct_wifi|ble|other` and `pathweft link down --socket S --address A`.
- Tested (loopback, automated): two nodes with `discovery: true` and no links, `link_up` live on each side, a `send` delivered over the discovered path, then `link_down`; validation limits; refusal when discovery is off.

## Neighbours on the local network (E-18 step 1, 17 December 2026)

Phones and computers on one Wi-Fi or Ethernet network find each other by themselves, and their links join discovery as Bluetooth links do (discovery decisions 3, 4 and 7). Nobody enters an address. Owner's report that started it (17 Dec 2026): "only bluetooth chat works, even though we are on same wifi".

**Mechanism: our own small UDP multicast announcement**, not Android's NSD (mDNS/DNS-SD). The same code runs on Android, Linux, macOS and the Pi (the node is shared); it needs no new dependency, only a few socket options through `libc`, which the node already used; it is easy to bound (one 17-byte datagram, nothing to resolve, no names); and loopback multicast lets one test process run several nodes. NSD would have needed an mDNS implementation on the desktop, a service name for every device and one resolve at a time on older Androids. Android needs a multicast lock to hear others reliably (`CHANGE_WIFI_MULTICAST_STATE`, granted without asking) and, on Android 17, `ACCESS_LOCAL_NETWORK`, which the app already asks for.

**Who names the network.** The node never picks one by itself, so it never announces on mobile data or a VPN. The host sends `{"command":"lan","interface":"192.168.1.20/24"}` (this device's IPv4 address on the network and the prefix; optional `"port"`, default 47180) and `{"command":"lan"}` to stop. Android does it from `LanWatch.kt`: only Wi-Fi and Ethernet networks without `TRANSPORT_VPN` (and with `NOT_VPN`), Wi-Fi first; a Wi-Fi without internet counts. On a desktop the owner runs `pathweft lan on --socket S --interface 192.168.1.20/24` (and `pathweft lan off --socket S`). The node accepts only private (10/8, 172.16/12, 192.168/16), link-local (169.254/16) and loopback addresses with a prefix of 8 to 30, not carrier-grade NAT (100.64/10, which VPNs such as Tailscale use), and only when its TCP listener is reachable there (`0.0.0.0`, or that address). Desktop requests are idempotent. Android reports a join even when a new network gives it the same address, so the node reopens its listener. The request is refused without discovery (`discovery` or `links`) and without Protected Links, and it is in memory only: no new config field.

**Wire format.** UDP to group `239.255.80.87` (organisation-local scope, RFC 2365), port 47180, IP TTL 1, multicast loop on, sent from and joined on the named interface only:

| Bytes | Field | Value |
|---|---|---|
| 0–4 | magic | `PWLAN` |
| 5 | version | 1 |
| 6 | flags | bit 0: leaving (the sender stops announcing on this network); other bits must be 0 |
| 7–8 | port | the sender's TCP listen port, big-endian, not 0 |
| 9–16 | nonce | 8 random bytes, new for every announcement |

17 bytes, nothing else: no name, key, node ID, contact ID or counter. A datagram of another length, version, magic or with unknown flags is ignored, so a later version can say more under a new version number. The receiver takes the address from the datagram's source IP, which must be a device address (not the network or broadcast address) of the named subnet.

**What a node does.**

- It announces once when the network is named, then every 20 to 22 s (random), and once more soon (at most every 2 s) when it lists a new neighbour, so the newcomer does not wait for the next round. A phone's timers stand still while it sleeps (E-53), so a datagram it hears while the last announcement is 20 s old by the wall clock makes it announce at once.
- It ignores its own announcements: the last 16 nonces it sent, and its own address with its own port. Another node on the same machine (same address, other port) is a neighbour.
- A neighbour heard for the first time becomes a discovery link of kind `lan` to `source IP:port`: a Protected Link that this node dials (never a plain link, and no `expected_peer`, as on phones). From then on the handshake and the discovery codes do the rest, exactly as for a listed LAN link: both sides list each other, greet, bind and search. The link joins and leaves without a restart. It does not become a feed neighbour (as Bluetooth adapter links do not), so nothing but discovery traffic goes to a stranger. An address that is listed already (the owner's settings, `link_up`) is left alone; a `link_up` for an address found on the network takes that link over.
- A never-bound link loses its place after 65 s even if announcements continue. A link goes when its neighbour has missed 65 s of announcements and lacks a current discovery binding or has a failed dial during that silence, when the neighbour says it leaves, when it is still unbound after 30 s and its last TCP dial or Protected Links handshake failed (then that address is not listed again for 5 minutes), when the network changes or is unnamed, and with the node. The node then also closes its connection to that address. When the network goes or the node stops, it sends one "leaving" announcement first (also when the node's task is dropped), so its neighbours drop their links at once instead of a minute later.

**Bounds.** At most 8 links found this way, with at most 2 per IP address (Bluetooth: 4; a link over Wi-Fi costs one TCP connection each way and a greeting every 30 s, so a home with a few phones, a laptop and a relay fits, and with 4 Bluetooth links a phone stays under the node's 16 discovery links); 20 datagrams a second looked at (burst 40), the rest read and dropped unparsed; one new neighbour every 2 s (burst 4); announced TCP ports must be at least 1024, and an unbound link opens a TCP connection at most once every 10 s. The node remembers up to 256 addresses in cooldown. While the node is announced, new protected TCP connections from one address that is not loopback are limited to 1 a second (burst 8, 256 addresses), on top of the existing limits of Protected Links (16 handshakes at once, 32 held inbound links, 4 per address, a valid first frame). After a socket error the node tries again 10 s later, or when the host names the network again; three announcements in a row that cannot be sent end the run (the network has gone).

**Cost and path choice.** A `lan` link costs 1, Bluetooth 4, plus 2 for each relay on battery (see [Cost](#cost-crude-unauthenticated)). Each link binds independently when the greeting identifies that link. The target answers the lowest-cost copy of a request, so Wi-Fi wins when both links work. When Wi-Fi goes away, an existing Bluetooth binding can carry the next search immediately. The second link to a neighbour is not closed: only two protected Bluetooth links are recognised as the same neighbour (E-40).

**Status and events.** `status` → `discovery.lan`: `on` (the socket is open and announcing), `interface`, `port`, `links` (automatically listed LAN links currently bound), `max_links`, `announced`, `heard` (announcements of others), `unreachable` (addresses currently heard on this Wi-Fi whose dial failed within 30 s and never bound, up to 256, cleared after 65 s silent, on a leaving notice, on bind, or on network change), `inbound_refused`, `error`; never a neighbour's address. Events: `lan_on` (with the interface), `lan_off`, `lan_error`, `lan_link` (`up` and the neighbour's address; local diagnostics only). The Network screen counts a `lan` path as Wi-Fi; Android's Wi-Fi row says how many Pathweft devices it found there.

**Who learns what on the local network.** Everyone on the subnet can see Pathweft at a particular address and port. Android opens a separate TCP listener on the selected address with an OS-assigned ephemeral port on each join. The advertised Android listener accepts only discovery frames, including routed packets. Its accepted sessions end with the network. Protected TCP greetings must identify one listed link. A shared IP with multiple listed ports cannot create a binding from an incoming greeting alone. The multi-process demo retains echo matching only when every listed link is TCP on the same loopback IP as the incoming connection. The ordinary node listener remains available for configured routes. A desktop keeps its listening port during a run and can use a fixed port across restarts. Reusing a port helps correlate networks. Rotation reduces this clue but does not guarantee anonymity.

Any local participant can become a neighbour. It can test search tags against known public keys, infer the origin from an initial hop count of eight, see the size of the heard list and power flag, and correlate echoes with Bluetooth. The operator sees direct endpoints, timing and volume. Only announcements are restricted to the named network. Direct connections use system routing, potentially via VPN or mobile data. A forged announcement can consume limited places, trigger a bounded dial or make a link drop early.

**Known limits.**

- Not yet run on two real phones or two computers on one Wi-Fi; Wi-Fi access points may filter multicast, and client isolation (common in guest and public networks) blocks every link between devices.
- When the Wi-Fi goes away on one phone without a word (out of range, Wi-Fi switched off), the other keeps its link until announcements have been absent for 65 s and the binding expires (up to 90 s from the last greeting) or a dial fails; until then it may send over that link into nothing. With the network unnamed while it was still there, or a node that stops, the neighbours drop their links at once.
- A phone whose default network is mobile data while it is on a Wi-Fi without internet may route its own connections to the other phones over mobile data, so its links may not come up (not tested; Android chooses the network for each connection).
- A phone that makes a Wi-Fi hotspot does not announce itself on it: the hotspot is not a network that Android reports to apps. The phones that join it do find each other.
- IPv4 only. A VPN that takes all traffic, including the local network, can stop the links.
- On macOS the node needs the local-network permission, which depends on the program that starts it (LAN test); not tested.
- Android requests multicast reception for 30 seconds on joining Wi-Fi, unlocking and every three minutes while awake. Timers can slip during sleep. Other multicast traffic can also wake the phone while the lock is held. Discovery can take until a shared window. Active links exchange greetings independently. Measure overnight on both phones (H-6).

**Tests.** Node tests (`node/lan.rs`, `node/tests/lan_neighbours.rs`) cover loopback discovery, Wi-Fi path choice and Bluetooth fallback, valid and malformed announcements, link admission and per-IP limits, paced dials, asymmetric announcements, expiry and cooldown, bound-link status, protected inbound rate limiting, and isolation from feed neighbours. The inbound limiter wiring test needs a non-loopback IPv4 route on the test host. Core tests cover the arrival-link binding when a third node passes on a code. A CLI run with two desktop processes on loopback (`pathweft lan on`, a send with no route) was delivered. Android: JVM tests for the choice of network and the requests (`LanNetworksTest`), VPN capability mapping and multicast lock pairing (`LanWatchTest`), the switch (`NodeSwitchesTest`) and the Wi-Fi row (`NetworkModelTest`). Virtual phones cannot hear each other's multicast (each emulator has its own network), so on one virtual Android 17 phone only this was checked: the app named its Wi-Fi, the node announced on it every 20 s, the multicast lock was taken, a restart of the node and the switch off and on worked, and nothing crashed (internal Android notes).
