# Announcement feeds — specification

**What this is.** The technical spec of announcement feeds: one-way public channels where one admin signs every post and anyone with the feed's card can read and verify it. Phase 1 covers keys, card, signed post, verification, local store and CLI. Phase 2 covers spreading and catch-up between devices.

**Status, 22 Nov 2026.** Both phases are built and tested on the M1 (loopback, multi-process demo). Catch-up from a listed relay passed on the Android emulator (repeated under identity v2) and on the Moto g52 (Android 16, 19 Nov). Android has feed UI ([Android feeds](android.md#feeds-on-android)); publishing is desktop-only. Not tried: Bluetooth or LAN paths, live push to a phone. Owner decisions are marked "decided"; the rest of Phase 2 is the implemented design. Open items: [PENDING](../PENDING.md).

A **feed** is a one-way public channel. One admin signs every post; anyone who has the feed's card can read and verify it. It is public by design: it is signed, not encrypted. Private groups come later.

**Naming.** Pathweft already uses "app channel" for the encrypted channel an app seals messages with. Announcement channels are therefore called **feeds** in code, wire formats and cards, to avoid confusion. A feed card must never parse as a contact card.

## Feed key and identity

- A feed has its own **Ed25519 signing key** (libsodium `crypto_sign_detached`/`crypto_sign_verify_detached`). It is generated independently and is not derived from the node's X25519 identity.
- **Feed ID** = lowercase hex of SHA-256(`"pathweft/feed-id/v1\0"` ‖ 32-byte public key).
- The private key lives in a mode-0600 file in a private directory, like the node identity file. Losing it means starting a new feed. There is no recovery in version 1 (a pre-arranged offline backup key may be added later).

## Feed card

`pathweft:feed/1/<64 lowercase hex public key>/<4 hex checksum>[/<name>]`, at most 128 characters, strict parsing, same name rules as contact cards (1–32 ASCII letters, digits, `_`, `-`). Checksum = first 2 bytes of SHA-256(`"pathweft/feed-card/v1\0"` ‖ key ‖ name). The checksum catches typos only; the name is an untrusted label. A QR code carries the card text. Following a feed means "I accept posts signed by this key".

## Post wire format

All integers are big-endian. A post is these exact bytes (**the bytes carried are the bytes signed and verified; never re-serialise**):

| Field | Size | Notes |
|---|---|---|
| version | 1 | `1` |
| feed key | 32 | Ed25519 public key |
| number | 8 | starts at 1, strictly increasing per feed; gaps allowed |
| kind | 1 | `0` post, `1` correction, `2` retraction |
| target | 8 | `0` for a post; for a correction or retraction, the number of an earlier post in the same feed (must be ≥ 1 and < `number`) |
| published_ms | 8 | admin's wall clock, ms since the Unix epoch (advisory) |
| expires_ms | 8 | must be greater than `published_ms`; `expires_ms − published_ms` (the **lifetime**) must be 1 s to 7 days |
| text length | 2 | ≤ 2048; must be 0 for a retraction, ≥ 1 for post and correction |
| text | n | valid UTF-8, no NUL |
| signature | 64 | Ed25519 over `"pathweft/feed-post/v1\0"` ‖ every preceding byte (including the feed key) |

Total size is at most 1 + 32 + 8 + 1 + 8 + 8 + 8 + 2 + 2048 + 64 = 2180 bytes, well inside the 32 KiB frame. Anything that does not parse exactly is rejected. The hop count and any transport wrapper stay **outside** the signature.

CLI and test carriage: lowercase hex of the exact bytes.

## Rules for readers and stores

- **Verify first.** Reject a post whose signature, version, lengths, text, kind/target rules or lifetime bounds are wrong. A post is accepted only for a feed the device follows (or, for a relay, under the Phase 2 rules).
- **No editing.** A correction (kind 1) replaces the displayed text of `target`. A retraction (kind 2) removes `target`. Both must come from the same key and refer to an earlier number. Apps show the latest correction and hide retracted posts. Devices that already saw the original may keep it; the app says so honestly.
- **Duplicates.** Identical bytes are ignored.
- **Same number, different bytes (equivocation).** Keep the first accepted post, reject the second, and record a `conflict` marker on that feed (surfaced to the user as "this feed signed two different posts with number N; its key may be compromised"). No tiebreak is possible without a clock both sides trust.
- **Expiry.** Posts have a signed lifetime. A device with a trusted wall clock drops a post after `expires_ms`. A device without one (for example a relay with no battery-backed clock) uses the post's signed lifetime as a **local age budget** from when it first saw the post, under its own maximum holding limits. No relay can hold a post longer than the lifetime the admin signed, measured by its own timer. Default lifetime when not specified: 24 hours.
- **Tombstones.** A retraction is kept until its target's expiry or the per-feed cap, whichever comes first; a retraction for a number the device has not seen is kept so a late arrival of the target is dropped.
- **Bounds.** Per feed: keep at most 64 posts (oldest by number are dropped first) and 64 retraction markers. A device follows at most 64 feeds. Reject oversized input before parsing.

## Publishing

- The publisher persists the **next post number durably (write, fsync, atomic rename) before signing and releasing a post.** A crash may leave a gap, never a reused number.
- Publishing requires the feed's private key file. Text is limited to 2048 bytes and must be UTF-8.

## Phase 1 build scope

1. `pathweft-core`: Ed25519 wrapper inside the existing unsafe boundary (`crypto.rs`); a new `feed.rs` module with `FeedKey`/`FeedId`/`FeedCard`/`FeedPost` (encode, decode, verify) and a pure in-memory `FeedStore` implementing the reader rules; errors; tests.
2. `pathweft-node`: durable follow list and post store, feed key file handling, atomic persisted post counter, bounded file formats like the inbox.
3. `pathweft-cli`: `pathweft feed new|card|follow|unfollow|list|post|correct|retract|ingest|read` (offline, local files; `ingest` takes hex).
4. Tests: RFC 8032 known-answer signature; each signed field mutated individually fails verification; wrong feed key, truncation, trailing bytes, oversized text, bad lifetimes, kind/target rules; equivocation marker; bounds; crash-safe counter; card cannot parse as contact card and vice versa.

## Phase 2 — spreading and catch-up

**Decided by the owner (19 November 2026): who carries a feed.** A device stores only feeds it follows. Personal devices carry only feeds their owner follows. A relay carries a feed only because its owner follows that feed on the relay, subject to the same per-feed caps. There is no automatic carrying of unfollowed feeds, so a flood of valid posts from many junk feeds cannot fill anyone's storage. A relay owner can always follow a feed that a user hands to them.

Beyond that decision and the catch-up rule at the end of this file, the Phase 2 design below was proposed by Claude (reviewed by the advisor), then implemented; the owner has not reviewed it in detail.

**Neighbours.** A device exchanges feed posts with its direct neighbours: the static addresses in `feeds.neighbours` plus links brought up by discovery. Neighbours are unauthenticated TCP peers, which is safe because every post is signed. A receiver cannot tell which neighbour a request came from (loopback and the Bluetooth bridges all arrive from 127.0.0.1), so all limits are node-wide.

### Per-item reach and age (travels with the item)

Each held item carries two local numbers that are **outside the signature and unauthenticated** (an honest-relay courtesy, like `remaining_hops` today):

- **`hops`**: handoffs this device may still make. A publisher chooses 1 to 3 (default 3, the decided announcement reach). On the wire, `hops_left` counts the handoff being made. A receiver stores `hops_left − 1` and only forwards or serves the item while its stored `hops` ≥ 1, sending `hops_left = hops`. A receiver clamps any value above 3 to 3. So a 3-hop post reaches three devices out from the publisher and goes no further, **by push or by sync**.
- **`age_ms`**: how long the item has existed along its path. A device records `age_at_arrival` plus its own monotonic elapsed time since arrival, and sends the sum as `age_ms` when it forwards or serves the item. An item whose `age_ms` is at least its signed lifetime is refused or dropped. Because age travels with the item, two clockless devices cannot keep re-serving a post to each other past its lifetime (the age only grows). A dishonest device can understate the age; this is the same honest limit as the relay age budget in [relays and storage](relays-and-storage.md).

A device with a trusted wall clock (`feeds.trusted_wall_clock`, default `false`) additionally drops an item at `expires_ms` and refuses far-future posts (Phase 1 rules). Both limits apply; the stricter wins.

**Restart rule.** A trusted-clock node records the wall-clock save time as `saved_at_ms` in `following.json`. On restart, it adds the time since that save to each held item's age and drops expired items. The added age is capped at the longest allowed lifetime of 7 days. A backwards clock adds zero, as does loading an older file without a save time. A clockless node ignores and omits the field. On restart it keeps only its own feed, drops expired posts from that feed using the publisher's clock, and can rebuild other feeds by catch-up.

### Wire protocol

One request and one response per TCP connection. The request is a single frame whose bytes start with the ASCII prefix `PWF1` followed by JSON (as the mailbox uses `PWM1`); the response is one JSON frame. Frames are at most 32 KiB; all bodies are bounded before parsing.

- **Push** `{"kind":"post","hops_left":N,"age_ms":A,"post":"<hex>"}` → `{"ok":true,"outcome":"..."}`. A device pushes a newly accepted item to **all** its neighbours (including the one it came from, which answers `duplicate`). **Cheap check first:** the receiver compares the feed key (bytes 1–32 of the post, after a length check) against its followed set and answers `ignored` **without verifying the signature** when the feed is not followed.
- **Forwarding.** A device forwards only when `ingest` returns `Stored`, `Corrected` or `Retracted` (first acceptance; a duplicate never forwards, so there are no loops) and the stored `hops` ≥ 1. Neighbours are pushed to independently, with items sent in queue order to each neighbour. After a failed exchange, retry that neighbour up to three times, waiting 2, 8 and 30 seconds after successive failures. A link-down notice cancels pending pushes and retries for that neighbour. The shared queue holds up to 256 items waiting to start a push to at least one neighbour. Feed status reports `forward_dropped` for items skipped because the queue was full and `push_failed` for pushes to a neighbour that still failed after the last retry.
- **Catch-up** takes two requests so it converges. `{"kind":"list","feed":"<hex key>"}` → `{"numbers":[...]}` : every item number the responder holds for that feed with stored `hops` ≥ 1 (at most 192, since there are at most 64 posts, 64 corrections and 64 retractions per feed). Then `{"kind":"get","feed":"<hex key>","numbers":[up to 5 numbers]}` → `{"items":[{"hops_left":N,"age_ms":A,"post":"<hex>"},...]}`. The requester fetches only numbers it lacks and that are above its floor, **ingests in ascending number order** (so a correction never arrives before its target), and fetches at most 24 items per neighbour per feed per round.
- **Rounds.** A round runs against a `feeds.sync_from` relay at startup, when a link to that relay comes up, and then every 5 minutes (configurable, minimum 30 s). Other neighbours never get rounds (see "Catch-up from relays only"). At most 8 followed feeds are synced per round, in rotation. The responder answers for any feed it holds, since posts are public. A separate background task runs one catch-up round at a time. A stalled relay does not delay housekeeping or disk saves. The node batches disk saves with a 5-second minimum between writes.
- **Limits.** Node-wide token bucket of 40 feed requests/second (burst 80), at most 8 concurrent feed exchanges, and oversized or malformed requests rejected before handling. Outbound exchanges and inbound reply writes each have up to 8 seconds. The shared connection handler still has 2 seconds to read the first frame. Test slow phone and radio links (H-13) before deciding whether feed requests need more read time.

**Privacy cost (owner should know).** Catch-up tells each neighbour which feeds a device follows, a stable fingerprint that conflicts with anonymous personal devices. Pushes can also leak follows through their replies. The rule now: a device answers neighbours truthfully, and serves catch-up (`list`, `get`), only with `feeds.serve_neighbours` set to `true`. By default every push gets the same reply, `{"ok":true,"outcome":"received"}`, whatever happened inside the node, and catch-up requests are refused with `not available`. The node still verifies, stores and forwards internally exactly as before, and its own status counters stay accurate. Client-side catch-up (`feeds.sync_from`) is separate: it needs the relay it names to serve. **Catch-up runs only against the relays listed in `sync_from` (empty by default), and `serve_neighbours` is off by default.**

### Local files and control

- A running node holds `feed.node.lock` for its whole lifetime, so `--dir` file mode fails fast instead of writing underneath it. `feed.lock` is the short per-write lock that every writer takes.
- A running node accepts control requests `feed_new`, `feed_card`, `feed_publish` (with `hops` 1–3), `feed_ingest`, `feed_follow`, `feed_unfollow`, `feed_list` and `feed_read`. The CLI uses them with `--socket` (a running node's private local command channel) and keeps its file-only mode with `--dir`. `feed_ingest` verifies one signed post and stores it locally with zero hops left, so it is never forwarded to neighbours, matching `--dir` file mode.

### Build order and acceptance tests

Step A (core store): per-item `hops` and `age_ms` with a monotonic clock injected for tests, `is_followed` pre-check on the raw key bytes, export/restore of the metadata, the restart rule. Step B (node): the protocol in its own module `feeds_net.rs` or `feeds/` (like `mailbox/`) with a few hook lines in `node.rs`, config, rate limits, control requests, the node-held lock. Step C: CLI `--socket` mode and a multi-process loopback demo.

Acceptance (multi-process, loopback): P pushes to A who forwards to B and C (publisher hops 3: a fourth device D never receives it by push or by sync); a device that does not follow never stores or forwards; an unfollowed push is answered without signature verification (counter shows zero verifications); a late device catches up through list/get including gaps (it holds 21–26 but lacks 10–20) and deep feeds (more than 24 items over several rounds); corrections arrive after their targets; a duplicate never re-forwards; two clockless devices cannot keep a post alive past its lifetime by trading it; a clockless device discards everything on restart; a request flood is limited; malformed or oversized `PWF1` frames are rejected.

## Phase 1 implementation (19 November 2026)

Built and verified on the M1: Ed25519 wrapper (RFC 8032 known-answer vector), `pathweft_core::feed` (cards, signed posts, store), `pathweft_node::feeds` (publisher with durable counter, follow store), and `pathweft feed new|card|follow|unfollow|list|post|correct|retract|ingest|read`. Tests: 34 feed tests in core, 13 in node, 2 CLI integration tests. Removing signature verification makes the feed tests fail (checked by hand). Separate processes racing for the counter are untested (an advisory lock serialises writers; tested across threads). Linux and Android runs came with Phase 2.

Decisions made while building, now part of the spec:

- **Expired posts.** A device with a trusted clock drops an expired post on arrival. The local age budget for devices without a clock was not built in Phase 1; Phase 2 covers it with per-item `age_ms` (above).
- **Future-dated posts.** A device with a trusted clock refuses a post published more than 10 minutes ahead of its clock, so a far-future `published_ms` cannot defeat the 7-day ceiling. Without a clock the rule cannot apply; the age budget above must cover that case.
- **Publisher keeps its own posts in the follow store.** The node follows its own feed, so its posts are saved with the rest of `following.json` and survive a restart (Phase 2).
- **Retraction markers** are kept until the retraction's own expiry, so the CLI gives corrections and retractions a 7-day default lifetime. A retraction published with a short lifetime lets a late-arriving original through after the marker expires.
- **Corrections** attach to the held post they name; a correction for a post the device does not hold is ignored (and is lost if the post arrives later). Only the latest correction is kept.
- **Bounded memory floor.** When a cap evicts post N (or a marker for target T), the store refuses unseen numbers at or below N (or T). This keeps the bound but can drop a legitimate late-arriving old post.
- **Equivocation** is only detected for numbers still held.
- **Unfollowing** forgets everything about the feed, including conflict markers.
- **Known limit:** a correction or retraction may name a number that is itself a correction or retraction; the first post number is not required to be 1 on the reader side.
- **Storage:** the follow file is capped at 64 MiB so a completely full store is always writable; every command reads the whole file.

## Phase 2 implementation (19 November 2026)

Built and verified on the M1 (loopback only): per-item reach and age in `FeedStore`; the `PWF1` push/list/get protocol in `crates/pathweft-node/src/feednet/`; node config `feeds`; control requests `feed_follow`, `feed_unfollow`, `feed_publish`, `feed_list`, `feed_read` (not exposed on the restricted app socket); a node-lifetime lock so `--dir` file mode refuses a directory a running node holds; CLI `--socket` mode; and `scripts/feed_demo.py` (29 checks pass). Removing the unfollowed-push pre-check makes the node tests fail (checked by hand).

Config example (only `dir` is required):

```json
"feeds": {"dir": "feeds", "neighbours": ["127.0.0.1:50124"], "trusted_wall_clock": false, "sync_from": [], "sync_interval_secs": 300}
```

### Known gaps

The owner accepted these three limits on 4 December 2026.

- **Publisher reach (question 1).** A node stores its own post with the chosen hop count, up to 3. A local file accepts a stored count of 3. A post received over the network can store at most 2.
- **Parsing bounds (question 6).** The node checks the 32 KiB frame limit before parsing JSON. It checks the size of the hex text and the count of requested items after parsing.
- **Relay-only catch-up (question 8).** A node catches up only from its configured relays. Each chosen relay learns which feeds the device follows and when it connects.

Feed neighbour and `sync_from` addresses can be on other networks. Config loading refuses unspecified addresses, which mean any local interface, and multicast addresses, which name a group of receivers.

**Fixed on 4 December 2026 (E-4):**

- **Static neighbours stay after `link_down`.** A static neighbour (an address fixed in the node's `feeds.neighbours` setting rather than discovered on the fly) is no longer dropped from the feed neighbour list when a `link_down` command reports that a dynamic link to that address went away. Dynamic-only neighbours are still removed.
- **CLI `--socket` for `new`, `card` and `ingest`.** All `pathweft feed` commands now work through `--socket` (talking to a running node over its local control socket, a private command channel on the same machine) as well as through `--dir` (file-only mode). `feed_ingest` stores a verified post locally without forwarding it to other devices.

Remaining to-dos and untested paths: [PENDING](../PENDING.md).

### Tests and evidence

| What | Result |
|---|---|
| Phase 1 and 2 on the M1 (loopback, `scripts/feed_demo.py`) | pass (19 Nov) |
| First Linux run | exposed a flaky catch-up test; fixed (see Echo fix below, 19 Nov) |
| Android emulator: follow, read, unfollow, catch-up from a listed relay | pass (19 Nov; repeated under identity v2) |
| Moto g52 (Android 16): same tests, plus one camera scan of a feed QR code | pass (19 Nov); one person, one phone |
| Bluetooth or LAN paths, live push to a phone | not tried |

### Echo fix (19 November 2026)

The first Linux run exposed a flaky catch-up test (it failed 5 of 8 repeated runs on the M1 too). Cause: a device that caught up from neighbour A pushed every item it fetched straight back to A, and A's node-wide request limit then refused the device's own catch-up requests ("rate limited"). Items fetched by catch-up are no longer pushed back to their source (regression assertion in the late-device test). A push receiver still cannot tell who pushed to it, so pushed items are still echoed to every neighbour and answered as duplicates; this chatter is bounded by the node-wide limit and is a known inefficiency.

## Catch-up from relays only (decided by the owner, 19 November 2026)

Personal devices do **not** answer catch-up requests and never reveal what they follow. Catch-up comes from **relays**, which are public infrastructure anyway.

- **Relays** (plugged-in, owner-run) set `feeds.serve_neighbours: true`. They answer `list` and `get` and report truthful push outcomes. A relay holds only feeds its owner follows on it.
- **Phones and laptops** keep `serve_neighbours: false` (uniform push replies, catch-up refused) and set `feeds.sync_from` to the relay address or addresses they have chosen. They run catch-up rounds only with those relays, when a relay link comes up and every `sync_interval_secs`. They still receive and forward live pushes from any neighbour.
- **Config change:** the boolean `feeds.sync` is replaced by `feeds.sync_from: [addresses]` (at most 8; empty means no catch-up). `sync_from` addresses are separate from `neighbours`: they are not pushed to unless also listed there. A `link_up` for an address that is in `sync_from` triggers a round; other addresses never do. Relays may list other relays in `sync_from` to catch up from each other.
- **What a chosen relay learns:** which feeds the phone follows, and when the phone connects. The owner chooses the relay; this is the cost of catch-up and the spec says so to the user.
- **What is lost:** phone-to-phone catch-up. A phone that was offline gets missed posts only through a relay it syncs from.
