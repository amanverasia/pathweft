# Compact binary encoding, fragmentation, and persistent replay handling — specification

> **Status (4 December 2026): Decided design, not built. Not reviewed by a second agent.**
> The owner decided all ten design questions (Q1 to Q10) on 4 December 2026 (PENDING D-17), accepting each recommendation. One point is still open and is decided when this is built: whether relays are told a per-message hops-left value on discovered paths ([Section 5.5](#open-item-hops-left-on-discovered-paths)). The decisions are listed in [Section 11](#11-decisions).

## Plain-language summary

Today, Pathweft sends network messages as **JSON** (JavaScript Object Notation: human-readable text with field names, quotes, brackets, and commas). Inside JSON, encrypted data is written as a list of decimal numbers separated by commas, which makes every encrypted byte take about 3.6 to 4 bytes on the wire. That works on fast Wi-Fi and Bluetooth during early testing, but it is far too large for **LoRa** (Long Range radio: a low-power radio that sends tiny packets slowly over long distances).

This specification designs **Pathweft Wire v2** for [PENDING item E-6](../PENDING.md):

1. **A compact, versioned binary format.** Raw bytes replace text labels, hex strings, and number arrays. Typical messages shrink by **5× to 20×**, without changing Pathweft's cryptography or message ceilings.
2. **Hop-by-hop packet splitting (fragmentation and reassembly).** Messages larger than a slow radio's single-packet limit are split cleanly into numbered pieces and put back together at the next device.
3. **Restart-safe duplicate checks (persistent replay handling).** Nodes remember recent authenticated messages on disk so an attacker cannot trick a restarted phone or relay into repeating old actions.

**Related documents:** [protocol](protocol.md), [protected links](protected-links-spec.md), [Bluetooth LE link](ble-link.md), [Android BLE](android-ble.md), [discovery spec](discovery-spec.md), [discovery decisions](discovery.md), [relay mailbox spec](relay-mailbox-spec.md), [mailbox invites](mailbox-invites-spec.md), [feeds spec](feeds-spec.md), [inbox](inbox.md), [outbox](outbox.md), [relays and storage](relays-and-storage.md), [app interface](app-interface.md), [identity v2](identity-v2-spec.md), [forward secrecy](forward-secrecy-spec.md), [group membership](groups-membership-spec.md), [Knit research](research/research-knit.md), [Reticulum research](research/research-reticulum.md), [PROJECT_PLAN](../PROJECT_PLAN.md), [PENDING](../PENDING.md).

**Design provenance ([PROJECT_PLAN.md](../PROJECT_PLAN.md), decision of 20 November 2026):** Pathweft Wire v2 is designed independently from public manuals and ideas. It credits **Reticulum** (compact binary framing and LoRa airtime discipline; [research](research/research-reticulum.md)) and **Knit** (layered wire compatibility, forwarding signed/encrypted bytes untouched, never reusing retired type codes, golden test vectors; [research](research/research-knit.md)) as design influences. No code is copied from either project.

---

## Plain-language terms used in this document

Every technical term is explained when first used. This table gives a quick summary:

| Term | Plain-language meaning |
|---|---|
| **Serialisation** | Turning in-memory data (like a message and recipient ID) into a sequence of bytes to send or save. |
| **JSON** | Human-readable text format (`{"text":"hi"}`). Easy to debug, wasteful on slow radios. |
| **Binary encoding** | Packing raw bytes side by side at fixed positions with short length numbers instead of text names. |
| **Hex (hexadecimal)** | Writing each byte as two text characters (`0`–`9`, `a`–`f`), which doubles the byte size. |
| **Base64 / base64url** | Writing every 3 binary bytes as 4 text characters, adding 33% overhead. |
| **Big-endian** | Writing multi-byte numbers with the largest (most significant) byte first, matching Pathweft's existing binary headers. |
| **Byte-0 dispatch** | Reading the very first byte of an incoming message to tell which protocol or version sent it. |
| **MTU** | Maximum Transmission Unit: the largest single packet a radio or link can carry in one shot. |
| **Fragmentation & reassembly** | Splitting one message into numbered pieces that fit a radio's MTU, then putting the original bytes back together at the receiver. |
| **AEAD** | Authenticated Encryption with Associated Data: encryption that hides the content and proves nothing in the message or its unencrypted header was changed. |
| **AAD** | Associated Data: unencrypted header bytes bound into an AEAD tag so tampering with them breaks verification. |
| **Nonce** | A number used once with an encryption key so identical messages encrypt to different bytes. |
| **TLV** | Tag-Length-Value: a self-describing optional extra field made of a 1-byte ID tag, a 2-byte length, and raw value bytes. |
| **Replay attack** | Recording a real past packet and sending it again later to trick a node into accepting an old action twice. |
| **Idempotent** | Safe to process more than once without causing a second side effect. |
| **Monotonic clock** | A stopwatch that only counts forward while the device is awake; unlike a wall clock, it never jumps backward. |
| **Half-duplex** | A radio that can listen or transmit at a given moment, not both at once. |
| **Duty cycle / airtime** | Radio rules limiting what share of each minute or hour a device may transmit on a shared frequency. |
| **L2CAP** | A Bluetooth LE stream channel that delivers an ordered sequence of bytes between two connected devices. |
| **Golden test vector** | A fixed sample input and its exact byte-for-byte output used to prove two programs agree. |
| **Fuzzing** | Feeding millions of random or broken inputs into a decoder to prove it rejects garbage safely without crashing. |

---

## 1. Accepted owner decisions and design basis

Every rule in this specification rests on decisions already recorded in the repository:

| Source | Decision / Date | Rule carried into this specification |
|---|---|---|
| [PROJECT_PLAN.md](../PROJECT_PLAN.md), [PENDING.md](../PENDING.md) E-6, [Knit research](research/research-knit.md) Q3 | **D-11 K3** (1 Dec 2026) | Build a **versioned** compact binary format **before** any LoRa work, **designed together with the link layer**. Put **additive compatibility rules** in this spec so relays forward newer versions instead of black-holing them. |
| [app-interface.md](app-interface.md) decision 8, [PROJECT_PLAN.md](../PROJECT_PLAN.md) | **D-7** (1 Dec 2026) | **Additive compatibility rule:** within a major version, changes only add; existing codes and fields never change meaning or disappear. |
| [PROJECT_PLAN.md](../PROJECT_PLAN.md) Stage 4, [PENDING.md](../PENDING.md) H-16 | **Stage 4** (18 Nov 2026) | LoRa targets the LilyGO T-Beam and Seeed XIAO ESP32S3 + Wio-SX1262 kit (exact board revisions and firmware remain unchecked). Do not assume interoperability with Meshtastic, MeshCore, Reticulum, or RNode without building and testing it. |
| [protected-links-spec.md](protected-links-spec.md) §1–2, §5, §8, [PROJECT_PLAN.md](../PROJECT_PLAN.md) | **Protected Links v1** (21–22 Nov 2026) | Fresh temporary (ephemeral) keys per link; personal devices stay anonymous while public relays prove their Identity v2 Ed25519 key; no silent downgrade; no wall clocks; keep the `32,768`-byte inner frame limit and `24,000`-byte discovery hop limit; future datagram radios (LoRa, ~200–255 byte MTUs) reuse the same handshake cryptography with sequence numbers and a replay window. |
| [protocol.md](protocol.md), [identity-v2-spec.md](identity-v2-spec.md), `crates/pathweft-core` | **Core bounds & crypto** | Reuse established cryptographic primitives already in `crates/pathweft-core/src/crypto.rs` (`libsodium-sys-stable` 1.24.5 and `sha2` 0.10), with zero custom cipher math. Existing payload and store limits stay unchanged (`MAX_TEXT_BYTES = 512`, `MAX_CHANNEL_BYTES = 64`, `DEFAULT_HOPS = 8`, `MAX_HOPS = 16`, `MAX_PLAINTEXT_BYTES = 8192`, `MAX_INNER_BYTES = 4096`, `MAX_FRAME_BYTES = 32768`, `MAX_SEALED_HOP_BYTES = 24000`, `MAX_SEALED_BYTES = 16 KiB` for mailbox copies, `MAX_FEED_POST_BYTES = 2180`). |
| [relays-and-storage.md](relays-and-storage.md), [PROJECT_PLAN.md](../PROJECT_PLAN.md) | **D-9, D-10, D-14** (18 Nov, 1 & 4 Dec 2026) | Relaying stays on by default (opt-out). Only dedicated relays store packets for others. Packet lifetimes run 1 s to 7 days (default 24 h). Private messages travel up to 8 hops; announcements up to 3 hops. Relays need not have a trusted wall clock. |
| [app-interface.md](app-interface.md) principle & decision 5 | **Platform principle** (18 Nov 2026) | Pathweft paces large transfers on shared slow radios for fairness rather than hiding or blocking them. Multi-megabyte item splitting (`E-8`) sits above single-frame fragmentation. |
| [inbox.md](inbox.md), [PROJECT_PLAN.md](../PROJECT_PLAN.md) | **S-21** (23 Nov 2026) | Received messages are keyed by **(sender, message ID)** so one contact reusing an ID can never block another contact's message. |
| [PENDING.md](../PENDING.md), [sessions.md](sessions.md) | **E-23, D-13** (3–4 Dec 2026) | Time-based expiry of skipped keys (8 days) uses the device clock only when set (`>= 1 Jan 2025`); clockless hosts rely on count caps until D-13 is revisited with `H-8`. |

---

## 2. What is encoded today and measured sizes

### 2.1 Why today's wire format is too big

Pathweft currently serialises five network frame families in JSON, wrapped inside either a 4-byte TCP length prefix (`crates/pathweft-node/src/wire.rs`) or a Protected Links v1 encrypted `DATA` record (`crates/pathweft-core/src/link.rs`).

Measuring directly from `crates/pathweft-core` and `crates/pathweft-node` shows six sources of bloat:

1. **Decimal byte arrays (`[255,12,...]`):** `Envelope.nonce` (24 bytes) and `Envelope.ciphertext` (`Vec<u8>`) serialise as JSON arrays of decimal numbers (`serde_json` defaults for byte vectors/arrays). As measured in `crates/pathweft-node/src/size_bounds.rs`, a `C`-byte ciphertext becomes roughly **`3.57 × C` bytes** for real random ciphertext and up to **`4 × C + 3` bytes** in the worst case (every byte 3 digits wide).
2. **Hexadecimal text (`2×`):** A 32-byte `NodeId` becomes 64 characters, a 64-byte `PublicKey` becomes 128 characters, a 16-byte discovery `Code` becomes 32 characters, and a binary `FeedPost` (up to `2,180` bytes) doubles to `4,360` hex characters inside `PWF1`.
3. **UUID strings (`2.25×`):** Each 16-byte UUID is written as 36 hyphenated ASCII characters.
4. **Compounded Base64 (`1.33×` per layer):** Standard Base64 adds 33%. In direct `PWM1` mailbox deposits (`crates/pathweft-node/src/mailbox/protocol.rs` and `mod.rs`), a JSON-array `Envelope` (`~3.57×`) is sealed inside Base64 `Copy.sealed` (`1.33×`), then encrypted inside Base64 `Boxed` (`1.33×`) — compounding to roughly **`6.3×`** expansion.
5. **JSON field names and framing syntax:** Keys like `"domain":"pathweft/box/v1"`, `"remaining_hops"`, and punctuation add roughly 250–350 bytes per envelope layer.
6. **JSON string escaping:** Control bytes (like `0x01`) escape to 6 bytes (`\u0001`), turning a 512-byte control text into a `12,298`-byte JSON envelope (`size_bounds.rs`) that fails to fit inside a `Redelivery` wrapper today even though its raw content is only 512 bytes.

### 2.2 Pieces that are already compact binary

Pathweft already has four well-designed binary building blocks that Binary Wire v2 keeps unchanged:

| Existing binary unit | Location | Exact size |
|---|---|---|
| Protected Links v1 handshake (`Msg 1` / `Msg 2` / `Msg 3`) | `crates/pathweft-core/src/link.rs` | `34` / `178` / `145` bytes fixed |
| Protected Links v1 transport record header + AEAD tag | `crates/pathweft-core/src/link.rs` | `2` (len) + `1` (type) + `16` (tag) = `19` bytes per `DATA` record |
| Double Ratchet `Header` | `crates/pathweft-core/src/ratchet.rs` | `41` B (steady), `74` B (first flight, no hello ID), `82` B (first flight with hello ID) |
| Signed `FeedPost` (`decode_verified`) | `crates/pathweft-core/src/feed.rs` | `132 + text.len()` bytes (`132` to `2,180` B) |
| Discovery inner `RouteRequest.sealed` and `RouteReply.proof` | `crates/pathweft-core/src/discovery.rs` | `206` bytes (`sealed`), `99` bytes (`proof`) |
| Routed mailbox circuit datagram prefix | `crates/pathweft-node/src/mailbox/routed.rs` | `1` (kind) + `16` (circuit UUID) = `17` bytes |

### 2.3 Measured sizes: JSON v1 vs Binary v2

The table below compares **JSON v1** (measured from the exact Rust struct definitions using deterministic pseudo-random ciphertext matching the typical `3.57×` decimal distribution in `crates/pathweft-node/src/size_bounds.rs`) against **Binary v2** (using the decided AAD layout, [Q1](#q1--envelope-and-mailbox-encryption-binding), from [Section 5](#5-field-by-field-layouts-for-all-existing-message-types)). The last two columns show how many **LoRa** packets each message takes under a `200`-byte or `255`-byte MTU after the 23-byte LoRa protected-datagram wrapper (`177` B / `232` B unfragmented max, or `165` B / `220` B data per fragment; see [Section 8.4](#84-lora-stage-4-datagram-radio)).

| Message type & example | JSON v1 (typical B) | Binary v2 (B) | Size cut | LoRa pkts @200 B | LoRa pkts @255 B |
|---|---:|---:|---:|---:|---:|
| **Envelope:** Plain Text (10 B ASCII) | 1,424 | 141 | 10.1× | 1 | 1 |
| **Envelope:** Plain Text (512 B ASCII) | 3,213 | 643 | 5.0× | 4 | 3 |
| **Envelope:** Plain AppText (64 B channel + 512 B) | 3,492 | 708 | 4.9× | 5 | 4 |
| **Envelope:** Plain Text (512 B control chars) | 12,298 | 643 | 19.1× | 4 | 3 |
| **Envelope:** Plain Receipt | 1,549 | 145 | 10.7× | 1 | 1 |
| **Envelope:** Plain ReceiptRequest | 1,576 | 145 | 10.9× | 1 | 1 |
| **Envelope:** Hello (FS one-time key) | 1,658 | 169 | 9.8× | 1 | 1 |
| **Envelope:** SessionReset | 1,831 | 170 | 10.8× | 1 | 1 |
| **Envelope:** Secure Text 10 B (steady, 41 B hdr) | 2,107 | 219 | 9.6× | 2 | 1 |
| **Envelope:** Secure Text 10 B (1st flight, 82 B hdr) | 2,305 | 260 | 8.9× | 2 | 2 |
| **Envelope:** Secure Text 512 B (steady, 41 B hdr) | 4,484 | 721 | 6.2× | 5 | 4 |
| **Envelope:** Secure Text 512 B (1st flight, 82 B hdr) | 4,680 | 762 | 6.1× | 5 | 4 |
| **Envelope:** Secure AppText 64 + 512 B (1st flight) | 5,067 | 827 | 6.1× | 6 | 4 |
| **Envelope:** Secure Receipt (steady, 41 B hdr) | 2,066 | 207 | 10.0× | 2 | 1 |
| **Envelope:** Secure SessionAck (steady, 41 B hdr) | 1,835 | 191 | 9.6× | 2 | 1 |
| **Envelope:** Redelivery (Plain Text 10 B) | 6,487 | 272 | 23.8× | 2 | 2 |
| **Envelope:** Redelivery (Plain AppText 64 + 512 B) | 13,815 | 839 | 16.5× | 6 | 4 |
| **Envelope:** Redelivery (Secure Text 512 B 1st fl) | 18,073 | 893 | 20.2× | 6 | 5 |
| **Discovery:** Hello (0 heard codes) | 86 | 21 | 4.1× | 1 | 1 |
| **Discovery:** Hello (16 heard codes) | 644 | 277 | 2.3× | 2 | 2 |
| **Discovery:** RouteRequest (206 B sealed) | 616 | 265 | 2.3× | 2 | 2 |
| **Discovery:** RouteReply (99 B proof) | 367 | 157 | 2.3× | 1 | 1 |
| **Discovery:** RouteError | 108 | 36 | 3.0× | 1 | 1 |
| **Discovery:** Hop (Plain Receipt) | 2,286 | 247 | 9.3× | 2 | 2 |
| **Discovery:** Hop (Plain Text 10 B) | 2,118 | 243 | 8.7× | 2 | 2 |
| **Discovery:** Hop (Plain AppText 64 + 512 B) | 4,874 | 810 | 6.0× | 5 | 4 |
| **Discovery:** Hop (Secure Text 512 B 1st fl) | 6,458 | 864 | 7.5× | 6 | 4 |
| **Feed (`PWF1`):** Post Push (10 B text → 142 B post) | 338 | 157 | 2.2× | 1 | 1 |
| **Feed (`PWF1`):** Post Push (2,048 B text → 2,180 B post) | 4,414 | 2,195 | 2.0× | 14 | 10 |
| **Feed (`PWF1`):** List Request | 93 | 36 | 2.6× | 1 | 1 |
| **Feed (`PWF1`):** Get Request (5 numbers) | 114 | 77 | 1.5× | 1 | 1 |
| **Mailbox (`PWM1`):** Hello | 243 | 100 | 2.4× | 1 | 1 |
| **Account (`PMA1`):** AccountHello | 196 | 84 | 2.3× | 1 | 1 |
| **Mailbox (`PWM1`):** Deposit (AppText 64 + 512 B) | 6,910 | 888 | 7.8× | 6 | 5 |

*Worst-case note:* In JSON v1, if every ciphertext byte is `255` (3 digits + comma), Plain Text (10 B) grows to `1,566` B, Plain AppText (64 + 512 B) to `3,898` B, and 512 control characters to `13,814` B (`crates/pathweft-node/src/size_bounds.rs`). Binary v2 sizes are **exact and constant** regardless of byte values or control characters — so even a 512-byte control-character message fits cleanly inside a `Redelivery` wrapper (`775` bytes vs JSON's broken `>12 KB`).

---

## 3. Goals and LoRa radio constraints

### 3.1 Design goals

1. **Fit small LoRa packets wherever possible.** Short messages (`Plain` text, receipts, `Hello`, `SessionReset`, discovery `Hello`/`RouteReply`/`RouteError`, feed `List`/`Get`, mailbox `Hello`, small `Secure` texts/receipts at 255 B MTU) fit in **1 radio packet** instead of 8–20. Larger messages (`512`-byte texts, `Redelivery`, `DiscHop`, `2,180`-byte feed posts) drop from ~25–90 LoRa packets down to **2–14 packets**.
2. **Additive compatibility within a major version (D-11 K3, D-7).** Old devices skip unknown optional fields safely, reject unknown mandatory fields cleanly without crashing, and **relays forward unknown minor versions and `DiscHop` frames without dropping them**.
3. **Never re-encode authenticated or signed bytes (Knit lesson).** Relays and wrappers carry the exact encrypted or signed byte sequence verbatim.
4. **Bounds before allocation, strict canonical decoding.** Every decoder validates lengths and bounds before allocating memory, requires one canonical byte representation per value, and refuses trailing bytes.
5. **Designed with the link layer (D-11 K3).** Byte 0 cleanly separates Legacy TCP (`0x00`), Protected Links v1 (`0x01`), Binary Wire v2 (`0x02`), and legacy ASCII/JSON (`0x50` / `0x7B`). Protected Links handshakes (`34 / 178 / 145` B) already fit inside one 200-byte LoRa packet.
6. **Zero new cryptography crates and no wall-clock dependency.** Uses only existing `libsodium` + `sha2` wrappers in `crates/pathweft-core/src/crypto.rs`, and monotonic timers/counters for clockless devices like the Raspberry Pi Zero W and LoRa boards.

### 3.2 Radio facts vs unverified assumptions

The repository documents the following link facts:

- **LAN / TCP (`crates/pathweft-node/src/wire.rs`):** Reliable ordered byte stream; 1–`32,768` byte frames.
- **Bluetooth LE (`docs/ble-link.md`, `docs/android-ble.md`, `crates/pathweft-ble/src/bridge.rs`):** Reliable ordered L2CAP byte stream; 1–`32,768` byte frames copied in `8,192`-byte raw-pipe chunks; 31-byte legacy BLE advertising packet (plus scan response).
- **Protected Links v1 (`docs/protected-links-spec.md` §2):** Stream records up to `32,787` bytes (`2` header + `1` type + `32,768` payload + `16` tag). Specifically notes LoRa has **"~200–255 byte MTUs, dropped/reordered packets"**.
- **LoRa hardware & radio behavior (`PROJECT_PLAN.md` Stage 4, `PENDING.md` H-16, `docs/research/research-reticulum.md`):** Pathweft owns a LilyGO T-Beam and a Seeed XIAO ESP32S3 + Wio-SX1262 kit (revisions and installed firmware unchecked). LoRa links are half-duplex, sensitive to spreading factor/bandwidth/coding rate/TX power, and bound by regional airtime/duty-cycle limits (such as short ~15-second and rolling-hour windows).

The following radio parameters are **not** yet measured on Pathweft's hardware and are marked as **[Assumption]**:

- **[Assumption] Hardware FIFO ceiling:** Semtech SX1262 / SX127x LoRa transceivers have a 255-byte physical packet payload limit.
- **[Assumption] Variable usable MTU:** Depending on regional band rules and spreading factor (slow long-range modes vs faster short-range modes), usable LoRa payload after radio PHY/MAC headers may drop as low as ~51–222 bytes or sit near ~220–240 bytes. The fragmentation layer therefore takes `link_mtu` from the link adapter (targeting `200–255` B, and still functional down to `64` B).
- **[Assumption] Slow airtime and half-duplex loss:** Sending one LoRa packet takes roughly hundreds of milliseconds to a few seconds, and two nodes transmitting at once collide. Losing 1 of 5 fragments must re-send only that 1 missing fragment, not all 5.

---

## 4. Version field, byte-0 dispatch, and compatibility rules

### 4.1 Byte-0 separation across all protocols

Every Pathweft stream or datagram frame begins with a single version/dispatch byte that never collides with existing formats:

| First byte | Meaning | Source |
|---|---|---|
| `0x00` | Legacy unprotected TCP 4-byte `u32-BE` length prefix (`1..=32,768` is `0x00000001..=0x00008000`) | `crates/pathweft-node/src/wire.rs` |
| `0x01` | Protected Links v1 Handshake Message 1 (`LINK_VERSION = 0x01`) | `crates/pathweft-core/src/link.rs` |
| **`0x02`** | **Pathweft Binary Wire v2 (`BINARY_WIRE_MAJOR = 0x02`)** | **This specification** |
| `0x03..=0x08` | Reserved for future major wire versions (`> 2`) | This specification |
| `0x50` (`'P'`) | Legacy ASCII service prefixes (`PWF1`, `PWM1`, `PMA1`) | `feednet`, `mailbox` |
| `0x7B` (`'{'`) | Legacy JSON `Envelope` or Discovery `Frame` | `crates/pathweft-core/src/discovery.rs` |

Because `0x02` is distinct from `0x00`, `0x01`, `0x50`, and `0x7B`, a node can tell JSON v1 apart from Binary v2 inside a `ProtectedLink` `DATA` record (or after reading the 4-byte TCP frame length in legacy mode) in **one byte**, without guessing or parsing JSON first.

### 4.2 Common 4-byte outer header

Every Binary Wire v2 frame starts with these exact 4 bytes:

```text
Byte 0: major_version  (u8 = 0x02)
Byte 1: minor_version  (u8 = 0x00 for initial release)
Byte 2: frame_type     (u8, grouped by protocol family)
Byte 3: flags          (u8, bit 0 = has_extensions; bits 1..7 = type-specific or 0)
```

- **`major_version` (`0x02`):** Breaking wire layout changes increment `major_version`. Decoders reject any `major_version` they do not support.
- **`minor_version` (`0x00` initially):** Increments whenever additive features (new optional `frame_type`, new optional enum value, or new TLV extension tags) are defined within major version 2.
- **`frame_type`:** Grouped by high nibble (`0x0_` link/fragmentation, `0x1_` routed envelope, `0x2_` discovery, `0x3_` feed, `0x4_` mailbox exchange, `0x5_` mailbox account).
- **`flags`:**
  - **Bit 0 (`0x01`, `FLAG_HAS_EXTENSIONS`):** When `1`, a canonical TLV extension trailer immediately follows the fixed/body fields of the frame. When `0`, no TLV trailer is present.
  - **Bits 1..7 (`0x02..0x80`):** Only meanings explicitly defined for that `frame_type` in `minor_version 0` are permitted while `minor_version == 0`. Undefined flag bits on a frame with `minor_version == 0` MUST be rejected as malformed. For future extensions (`minor_version >= 1`), **prefer TLV tags over flag bits**, because unknown TLV tags carry explicit length and criticality rules whereas unknown bare flag bits cannot carry parameters.

### 4.3 Canonical TLV extension trailer (for additive growth)

When `FLAG_HAS_EXTENSIONS` (`0x01`) is set on an outer frame (or on a decrypted `Payload`, `Inner`, `MailboxBody`, or `AccountBody` using its own `flags` bit 0):

```text
ext_count (u8: 1..=32)
Repeat ext_count times:
  tag   (u8)
  len   (u16-BE, 0..=MAX_EXT_VALUE_BYTES)
  value (len raw bytes)
```

Strict validation rules (every decoder enforces all of these before accepting):

1. **No empty trailer:** If `flags & 0x01 != 0`, `ext_count` MUST be `1..=32`. Setting the flag with `ext_count == 0` is malformed.
2. **Strictly ascending unique tags (`tag[i] < tag[i + 1]`):** Prevents duplicate tags and guarantees every message has **one canonical byte representation**.
3. **Bit 7 (`0x80`) = Criticality ("must understand"):**
   - **Optional tags (`0x00..=0x7F`):** An older receiver that does not recognize the tag **skips `len` bytes** and continues decoding. A relay preserves unknown optional TLVs verbatim.
   - **Critical tags (`0x80..=0xFF`):** An older endpoint that does not recognize the tag **MUST reject** the frame (fail closed, without crashing or dropping the link).
4. **No trailing bytes:** The end of the last TLV value must equal the end of the frame/container.

### 4.4 Additive compatibility rules (D-11 K3, D-7)

Following owner decisions **D-11 K3** and **D-7** (and Knit's `WIRE_COMPAT.md` lessons recorded in [research-knit.md](research/research-knit.md)):

1. **Append/TLV only within `major_version = 2`:** Existing fixed fields never move, shrink, widen, or change endianness.
2. **Burned codes (never reuse):** Retired `frame_type`, `payload_kind`, `inner_kind`, error codes, or TLV `tag` numbers are permanently burned and documented as retired; they are never reassigned to a new meaning.
3. **Relay forwarding vs endpoint delivery:**
   - **Discovered paths (`DiscHop`):** Relays never decrypt or parse `DiscHop.sealed`, so a newer endpoint format (even a future `major_version`) inside `DiscHop.sealed` travels through older v2 relays **unchanged**.
   - **Manual routes (`Envelope`):** Within `major_version == 2`, a forwarding relay checks only the common 4-byte header, `id`, `source`, `destination`, `remaining_hops`, and structural TLV framing (not unknown TLV contents or ciphertext payloads). A relay forwards any `minor_version` of a v2 `Envelope`, decrementing only `remaining_hops` and preserving all remaining bytes (including unknown outer TLVs) **verbatim**. A relay must drop a bare manual-route `Envelope` whose `major_version` is greater than `2`; future major versions cross relays only inside `DiscHop.sealed`, which relays never read (decision [Q2](#q2--relay-forwarding-of-unknown-future-major-versions-on-manual-routes), decided by the owner on 4 December 2026 (D-17)). The outer 85 bytes are therefore not frozen across major versions.
   - **Endpoints:** An endpoint accepts any `major_version == 2` frame regardless of `minor_version` if all critical TLVs and the frame/payload type are understood; unknown `frame_type`, unknown critical TLV, or unknown `payload_kind` returns a local decode/rejection error (`record_rejected`) without tearing down a persistent link.
4. **Never re-encode authenticated or signed bytes:** Any byte slice covered by a signature or AEAD (`Envelope.ciphertext`, `Redelivery.packet`, `FeedPost`, `DiscHop.sealed`, `Copy.sealed`, future group events) is stored and forwarded byte-for-byte as received.

---

## 5. Field-by-field layouts for all existing message types

### 5.1 Canonical encoding rules

All Binary v2 layouts follow these fixed rules:

- **Integers:** Big-endian unsigned (`u8`, `u16`, `u32`, `u64`).
- **UUIDs (`id`, `message_id`, `label`, `copy_id`, `nonce`, `session`, `challenge`, `after`):** Exact **16 bytes** (`Uuid::as_bytes()`), checked non-nil (`!= [0; 16]`) wherever existing validation forbids nil UUIDs.
- **`NodeId` and 32-byte keys/hashes (`source`, `destination`, `feed_key`, `hk_public`, `failed_ratchet_pub`):** Exact **32 raw bytes**. Key fields forbidden from being all-zero (`hk_public`, `failed_ratchet_pub`, `NodeId`) are checked non-zero.
- **`PublicKey` (`client_key`):** Exact **64 raw bytes** (`enc[32] || sign[32]`), validated on decode with `PublicKey::from_bytes` (non-zero X25519 half and valid main-subgroup non-small-order Ed25519 point; [identity-v2-spec.md](identity-v2-spec.md)).
- **Discovery `Code` (`link`, `req`, `tag`, `label`, `heard`):** Exact **16 raw bytes**.
- **Strings (`text`, `channel`, `error`):** `len` + raw UTF-8 bytes (`std::str::from_utf8` validated on decode). No NUL terminator.
- **No implicit sizing / pre-allocation bounds:** Every variable field has an explicit length prefix bounded against its existing maximum **before** allocating heap memory. Total decoded frame size must equal the exact sum of its parsed fields (zero trailing bytes).

### 5.2 Frame type registry (`frame_type`, byte 2)

| `frame_type` | Name | Replaces (JSON v1) | Direction / Role |
|---|---|---|---|
| `0x00` | *Reserved invalid* | — | Rejected (catches zeroed buffers) |
| `0x01` | `Fragment` | *(new)* | Link-layer fragment chunk |
| `0x02` | `FragAck` | *(new)* | Link-layer selective fragment acknowledgement |
| `0x03..=0x0F` | *Reserved link control* | — | Future link-layer control |
| `0x10` | `Envelope` | Bare `Envelope` JSON | End-to-end routed message envelope |
| `0x11..=0x1F` | *Reserved envelope* | — | Future envelope extensions |
| `0x20` | `DiscHello` | `Frame::Hello` | Discovery link heartbeat & echo |
| `0x21` | `DiscRouteRequest` | `Frame::RouteRequest` | Discovery flooded route search |
| `0x22` | `DiscRouteReply` | `Frame::RouteReply` | Discovery path installation reply |
| `0x23` | `DiscRouteError` | `Frame::RouteError` | Discovery broken-label notice |
| `0x24` | `DiscHop` | `Frame::Hop` | Discovery source-hidden sealed hop |
| `0x25..=0x2F` | *Reserved discovery* | — | Future discovery/directory frames |
| `0x30` | `FeedPostPush` | `PWF1` `Request::Post` | Live feed item push |
| `0x31` | `FeedListReq` | `PWF1` `Request::List` | Catch-up available item numbers request |
| `0x32` | `FeedGetReq` | `PWF1` `Request::Get` | Catch-up fetch up to 5 items |
| `0x33` | `FeedReply` | `PWF1` `Reply` | Feed push/list/get response |
| `0x34..=0x3F` | *Reserved feed* | — | Future feed sync (e.g. digest sync) |
| `0x40` | `MailboxHello` | `PWM1` `Hello` | Direct/routed mailbox session start |
| `0x41` | `MailboxBoxed` | `PWM1` `Boxed` | Encrypted mailbox challenge/deposit/pickup |
| `0x42..=0x4F` | *Reserved mailbox* | — | Future mailbox exchange messages |
| `0x50` | `AccountHello` | `PMA1` `AccountHello` | Invite/label management session start |
| `0x51` | `AccountBoxed` | `PMA1` `AccountBoxed` | Encrypted redeem/label management message |
| `0x52..=0x5F` | *Reserved account* | — | Future account messages |
| `0x60..=0xEF` | *Reserved future families* | — | Unassigned |
| `0xF0..=0xFF` | *Reserved local/experimental* | — | Never routed across public links |

---

### 5.3 Link fragmentation frames (`0x01`–`0x02`)

Used only on small-MTU datagram links (LoRa), never on TCP or BLE streams. See [Section 6](#6-fragmentation-and-reassembly) for exact splitting and reassembly rules.

#### `0x01` `Fragment` (`12 + chunk_len` bytes before optional TLV)

| Offset | Field | Size (B) | Validation / Notes |
|---|---|---:|---|
| `0` | `major_version` | 1 | `0x02` |
| `1` | `minor_version` | 1 | `0x00` |
| `2` | `frame_type` | 1 | `0x01` |
| `3` | `flags` | 1 | Bit 0: `has_extensions`; bits 1..7 MUST be `0` (when `minor == 0`) |
| `4` | `msg_tag` | 4 | Sender-chosen non-zero (`!= 0`) random/monotonic `u32` identifying this fragmented frame on this link |
| `8` | `frag_index` | 1 | `0..frag_count` (0-based piece index) |
| `9` | `frag_count` | 1 | `2..=MAX_FRAGMENTS` (a single-piece frame is never fragmented) |
| `10` | `total_len` | 2 | `u16-BE`, `2..=MAX_FRAGMENTED_FRAME_BYTES`; full reassembled binary frame byte length |
| `12` | `chunk_data` | `chunk_len` | Exact expected chunk length for `(total_len, frag_count, frag_index)` (see §6.2) |
| end | *Optional TLV trailer* | var | Present iff `flags & 0x01 != 0` |

#### `0x02` `FragAck` (`9 + ceil(frag_count / 8)` bytes before optional TLV)

| Offset | Field | Size (B) | Validation / Notes |
|---|---|---:|---|
| `0..4` | Common header | 4 | `0x02`, `minor`, `0x02`, `flags` (bit 0: `has_extensions`; bits 1..7 `0`) |
| `4` | `msg_tag` | 4 | Non-zero `msg_tag` being acknowledged |
| `8` | `frag_count` | 1 | `2..=MAX_FRAGMENTS` (must match sender's fragmented transmission) |
| `9` | `received_bitmap` | `ceil(frag_count / 8)` | Bit `i` (byte `i / 8`, mask `1 << (i % 8)`) is `1` iff piece `i` was received cleanly; unused high bits in the last byte MUST be `0` |
| end | *Optional TLV trailer* | var | Present iff `flags & 0x01 != 0` |

---

### 5.4 Routed `Envelope` (`0x10`) and encrypted payloads

#### Outer `Envelope` layout (`111 + ct_len` bytes before optional TLV)

| Offset | Field | Size (B) | Validation / Notes |
|---|---|---:|---|
| `0` | `major_version` | 1 | `0x02` |
| `1` | `minor_version` | 1 | `0x00` |
| `2` | `frame_type` | 1 | `0x10` |
| `3` | `flags` | 1 | Bit 0: `has_extensions`; bits 1..7 MUST be `0` (when `minor == 0`) |
| `4` | `id` | 16 | Non-nil UUID |
| `20` | `source` | 32 | Sender `NodeId` (non-zero) |
| `52` | `destination` | 32 | Recipient `NodeId` (non-zero, `destination != source`) |
| `84` | `remaining_hops` | 1 | `0..=16` (`MAX_HOPS`, locally originated starts at `8` = `DEFAULT_HOPS`) |
| `85` | `nonce` | 24 | Fresh random 24-byte nonce from `randombytes_buf` |
| `109` | `ct_len` | 2 | `u16-BE`, `16..=MAX_CIPHERTEXT_BYTES` (min `18` for v2 payloads: `2`-byte header + `16`-byte tag) |
| `111` | `ciphertext` | `ct_len` | AEAD ciphertext + 16-byte tag |
| end | *Optional outer TLV trailer* | var | Present iff `flags & 0x01 != 0`; relays preserve immutable outer TLVs verbatim |

#### Envelope encryption and header binding (decision [Q1](#q1--envelope-and-mailbox-encryption-binding); decided by the owner on 4 December 2026 (D-17))

In JSON v1, `Identity::seal` uses `crypto_box_easy` and duplicates `domain`, `version`, `id`, `source`, and `destination` as JSON inside the encrypted plaintext (`ProtectedContent`), then verifies they match the outer envelope.

For Binary v2, **the immutable outer fields must be bound as AEAD Associated Data (AAD)** instead of being repeated (82–98 bytes) inside every encrypted packet:

```text
shared_dh   = x25519_dh(sender_x25519_sec, recipient_x25519_pub)   // refuses all-zero
box_key     = hkdf_sha256(salt = nonce, ikm = shared_dh, info = "pathweft/box/v2", 32)
aad         = "pathweft/box/v2\0" (16 B)
              || major_version (1 B) || minor_version (1 B)
              || id (16 B) || source (32 B) || destination (32 B)
              || immutable_outer_tlvs (0..N B, if any)
ciphertext  = aead_encrypt(box_key, nonce, aad, payload_bytes)     // XChaCha20-Poly1305-IETF
```

*Why:* Every primitive (`x25519_dh`, `hkdf_sha256`, `aead_encrypt` / `aead_decrypt`) already exists in `crates/pathweft-core/src/crypto.rs` (`libsodium`). Using AAD saves **82–98 bytes on every envelope**, which allows short plain texts (`141` B), receipts (`145` B), `Hello`s (`169` B), and `SessionReset`s (`170` B) to fit inside a **single** 200-byte LoRa packet (instead of splitting into 2 packets).

*`content_hash` for v2 envelopes (used for local duplicate detection in `Inbox` / replay):*

```text
SHA-256("pathweft/stored-envelope/v2\0" || major_version || minor_version
        || id || source || destination || nonce || ciphertext || outer_tlvs)
```

Mutable `remaining_hops` (and any future mutable hop-by-hop TLV tag if one is ever added) is excluded so a copy arriving with a different remaining hop count still hashes identically.

#### Decrypted `Payload` layout (inside `Envelope.ciphertext`, `<= MAX_PLAINTEXT_BYTES = 8192`)

| Offset | Field | Size (B) | Notes |
|---|---|---:|---|
| `0` | `payload_kind` | 1 | `0x01..=0x08` (see table below) |
| `1` | `payload_flags` | 1 | Bit 0: `has_extensions` (TLV trailer at end of `Payload`); bits 1..7 MUST be `0` |
| `2` | *Variant body* | var | Exact layout per `payload_kind` below |
| end | *Optional payload TLV trailer* | var | Present iff `payload_flags & 0x01 != 0` |

| `payload_kind` | Variant | Exact body fields (`offset` from start of body) | Validation rules (unchanged from `crates/pathweft-core/src/lib.rs`) |
|---|---|---|---|
| `0x01` | `Text` | `text_len (u16-BE)` + `text (UTF-8)` | `1 <= text_len <= 512` (`MAX_TEXT_BYTES`); valid UTF-8 |
| `0x02` | `AppText` | `channel_len (u8)` + `channel (ASCII)` + `text_len (u16-BE)` + `text (UTF-8)` | `1 <= channel_len <= 64` (`MAX_CHANNEL_BYTES`); valid dot-separated `AppChannel`; `1 <= text_len <= 512` |
| `0x03` | `Receipt` | `message_id (16 B)` | Non-nil UUID |
| `0x04` | `ReceiptRequest` | `message_id (16 B)` | Non-nil UUID |
| `0x05` | `Redelivery` | `packet_len (u16-BE)` + `packet (raw binary v2 Envelope)` | Nested `packet` decodes strictly as a valid `0x10` `Envelope`; `packet.remaining_hops == 8` (`DEFAULT_HOPS`); endpoints match outer envelope; `packet.id != outer.id` |
| `0x06` | `Hello` | `id (u64-BE)` + `hk_public (32 B)` | `id >= 1`; `hk_public != [0; 32]` |
| `0x07` | `Secure` | `hdr_len (u8)` + `header (hdr_len B)` + `rct_len (u16-BE)` + `ciphertext (rct_len B)` | `hdr_len` in `{41, 74, 82}` and `ratchet::Header::from_bytes` succeeds; `16 <= rct_len <= 4112` (`MAX_SECURE_CIPHERTEXT_BYTES`) |
| `0x08` | `SessionReset` | `failed_ratchet_pub (32 B)` + `reason (u8)` + `hello_floor (u64-BE)` | `failed_ratchet_pub != [0; 32]`; `reason` in `{0x01 NoSession, 0x02 UnknownHello, 0x03 Auth, 0x04 SkipLimit, 0x05 Malformed}`; `hello_floor >= 1` |
| `0x09..=0xFF` | *Reserved* | — | Never reuse; rejected on decode |

*Mixed-version `Redelivery` rule:* During migration, a `Redelivery` binary v2 wrapper carries a binary v2 `packet` (and JSON v1 wrappers carry JSON v1 `packet`s), so endpoints never mix encodings inside one envelope.

#### Decrypted `Inner` layout (ratchet plaintext inside `Secure.ciphertext`, `<= MAX_INNER_BYTES = 4096`)

| Offset | Field | Size (B) | Notes |
|---|---|---:|---|
| `0` | `inner_kind` | 1 | `0x01..=0x05` (`0x10..=0x1F` reserved for future E-7 group payloads) |
| `1` | `inner_flags` | 1 | Bit 0: `has_extensions` (TLV trailer); bits 1..7 MUST be `0` |
| `2` | *Variant body* | var | Exact layout per `inner_kind` below |
| end | *Optional inner TLV trailer* | var | Present iff `inner_flags & 0x01 != 0` |

| `inner_kind` | Variant | Exact body fields | Validation rules (unchanged from `crates/pathweft-core/src/secure.rs`) |
|---|---|---|---|
| `0x01` | `Inner::Text` | `id (16 B)` + `text_len (u16-BE)` + `text (UTF-8)` | Non-nil `id`; `1 <= text_len <= 512` |
| `0x02` | `Inner::AppText` | `id (16 B)` + `channel_len (u8)` + `channel (ASCII)` + `text_len (u16-BE)` + `text (UTF-8)` | Non-nil `id`; valid `AppChannel` (`<= 64` B); `1 <= text_len <= 512` |
| `0x03` | `Inner::Receipt` | `message_id (16 B)` | Non-nil `message_id` |
| `0x04` | `Inner::ReceiptRequest` | `message_id (16 B)` | Non-nil `message_id` |
| `0x05` | `Inner::SessionAck` | *(empty — 0 bytes)* | Exact 2-byte `Inner` total |
| `0x10..=0x1F` | *Reserved for E-7 groups* | — | Reserved for `GroupEvents`, `GroupHave`, and group messages |

---

### 5.5 Discovery frames (`0x20`–`0x24`)

#### `0x20` `DiscHello` (`21 + 16 × heard_count` bytes)

| Offset | Field | Size (B) | Validation / Notes |
|---|---|---:|---|
| `0..4` | Common header | 4 | `0x02`, `minor`, `0x20`, `flags` (bit 0: `has_extensions`, **bit 1 `0x02`: `powered`**, bits 2..7 `0`) |
| `4` | `link` | 16 | Sender's 16-byte link `Code` |
| `20` | `heard_count` | 1 | `0..=16` (`MAX_HEARD`) |
| `21` | `heard` | `16 × heard_count` | Up to 16 echoed 16-byte `Code` digests |
| end | *Optional TLV trailer* | var | Present iff `flags & 0x01 != 0` |

#### `0x21` `DiscRouteRequest` (`59 + sealed_len` bytes = `265` bytes with current 206 B `sealed`)

| Offset | Field | Size (B) | Validation / Notes |
|---|---|---:|---|
| `0..4` | Common header | 4 | `0x02`, `minor`, `0x21`, `flags` (bit 0: `has_extensions`, **bit 1 `0x02`: `powered_path`**, bits 2..7 `0`) |
| `4` | `req` | 16 | Random 16-byte request ID |
| `20` | `link` | 16 | Sender's 16-byte link `Code` |
| `36` | `tag` | 16 | Target blinding tag `SHA-256("pathweft/route-request/v1" || T_pk || req)[0..16]` |
| `52` | `hops_left` | 1 | `0..=8` (`MAX_HOPS_LEFT`) |
| `53` | `cost` | 4 | `u32-BE` accumulated path cost |
| `57` | `sealed_len` | 2 | `u16-BE`, `1..=512` (`MAX_SEALED_BYTES`) |
| `59` | `sealed` | `sealed_len` | Existing `206`-byte anonymous `crypto_box_seal`, kept unchanged ([Q10](#q10--discovery-routerequest-size-on-lora)). Decided by the owner on 4 December 2026 (D-17). |
| end | *Optional TLV trailer* | var | Present iff `flags & 0x01 != 0` |

#### `0x22` `DiscRouteReply` (`58 + proof_len` bytes = `157` bytes with current 99 B `proof`)

| Offset | Field | Size (B) | Validation / Notes |
|---|---|---:|---|
| `0..4` | Common header | 4 | `0x02`, `minor`, `0x22`, `flags` (bit 0: `has_extensions`; bits 1..7 `0`) |
| `4` | `req` | 16 | Request ID |
| `20` | `link` | 16 | Sender's 16-byte link `Code` |
| `36` | `label` | 16 | Installed path label `Code` |
| `52` | `cost` | 4 | `u32-BE` total path cost |
| `56` | `proof_len` | 2 | `u16-BE`, `1..=256` (`MAX_PROOF_BYTES`) |
| `58` | `proof` | `proof_len` | Existing `99`-byte authenticated `crypto_box` (`24` nonce + `59` plaintext + `16` tag) |
| end | *Optional TLV trailer* | var | Present iff `flags & 0x01 != 0` |

#### `0x23` `DiscRouteError` (`36` bytes fixed before optional TLV)

| Offset | Field | Size (B) | Validation / Notes |
|---|---|---:|---|
| `0..4` | Common header | 4 | `0x02`, `minor`, `0x23`, `flags` (bit 0: `has_extensions`; bits 1..7 `0`) |
| `4` | `link` | 16 | Sender's 16-byte link `Code` |
| `20` | `label` | 16 | Failed path label `Code` |
| end | *Optional TLV trailer* | var | Present iff `flags & 0x01 != 0` |

#### `0x24` `DiscHop` (`38 + [1] + sealed_len` bytes)

| Offset | Field | Size (B) | Validation / Notes |
|---|---|---:|---|
| `0..4` | Common header | 4 | `0x02`, `minor`, `0x24`, `flags`: bit 0 `has_extensions`; **bit 1 `0x02` = `dir`** (`0` `TowardTarget`, `1` `TowardRequester`); **bit 2 `0x04` = `has_hops_left`**; bits 3..7 `0` |
| `4` | `link` | 16 | Sender's 16-byte link `Code` |
| `20` | `label` | 16 | Path label `Code` |
| `36` | `hops_left` *(conditional)* | `0` or `1` | Present iff `flags & 0x04 != 0` (`0..=7`, i.e. `< DEFAULT_HOPS`, matching `discovery.rs:254`) |
| +0 | `sealed_len` | 2 | `u16-BE`, `1..=24,000` (`MAX_SEALED_HOP_BYTES`) |
| +2 | `sealed` | `sealed_len` | Anonymous `crypto_box_seal` to destination endpoint (`48` B overhead) |
| end | *Optional TLV trailer* | var | Present iff `flags & 0x01 != 0` |

*Plaintext inside `DiscHop.sealed`:*
- When `has_hops_left == 0` (envelope): `"pathweft/hop/v2\0"` (`16` bytes, replacing 15-byte `"pathweft/hop/v1"`) followed by the raw binary v2 `Envelope` (`0x10`) bytes verbatim.
- When `has_hops_left == 1` (routed mailbox datagram): `"pathweft/discovery/datagram/v2\0"` (`31` bytes) followed by `max_hops (1 B)` followed by the existing `mailbox/routed.rs` packet (`kind: u8 || circuit_id: [u8; 16] || payload_bytes`, where `payload_bytes` is a Binary v2 `0x40`/`0x41`/`0x50`/`0x51` frame).

#### Open item: hops-left on discovered paths

This is the one point of this specification that is **still open**. It is decided when E-6 is built.

Today a relay on a discovered path sees only the sealed hop, so it enforces only the fixed 8-hop discovery bound ([discovery spec](discovery-spec.md)). The conditional `hops_left` byte of `DiscHop` (above) exists only for routed mailbox datagrams. App sends queued with fewer than 8 hops still use the fixed discovery bound (E-16, D-17).

Open question: whether each `DiscHop` that carries an envelope should carry a hops-left value that relays read and decrement (using the existing `has_hops_left` flag and byte, or a TLV), or whether the hop count stays hidden inside `sealed` and discovered paths keep the fixed 8-hop bound.

---

### 5.6 Feed exchange frames (`0x30`–`0x33`, replacing `PWF1`)

`FeedPost` itself (`crates/pathweft-core/src/feed.rs`) is already a signed compact binary format (`132` to `2,180` B). Binary v2 removes `PWF1`'s JSON wrapper and hex doubling so `FeedPost` travels **as raw signed bytes verbatim**.

#### `0x30` `FeedPostPush` (`15 + post_len` bytes)

| Offset | Field | Size (B) | Validation / Notes |
|---|---|---:|---|
| `0..4` | Common header | 4 | `0x02`, `minor`, `0x30`, `flags` (bit 0: `has_extensions`; bits 1..7 `0`) |
| `4` | `hops_left` | 1 | `1..=3` (`MAX_FEED_HOPS`; values above 3 clamped to 3 on ingest, `0` refused as today) |
| `5` | `age_ms` | 8 | `u64-BE` path age in milliseconds |
| `13` | `post_len` | 2 | `u16-BE`, `132..=2180` (`MAX_FEED_POST_BYTES`) |
| `15` | `post` | `post_len` | Exact signed `FeedPost` wire bytes verbatim |
| end | *Optional TLV trailer* | var | Present iff `flags & 0x01 != 0` |

*Cheap unfollowed pre-check preserved (`docs/feeds-spec.md` §"Wire protocol"):* Byte offsets `16..48` (`post[1..33]`) hold the 32-byte `feed_key` at a fixed position, so the receiver checks `is_followed` before verifying the Ed25519 signature.

#### `0x31` `FeedListReq` (`36` bytes fixed before optional TLV)

| Offset | Field | Size (B) | Validation / Notes |
|---|---|---:|---|
| `0..4` | Common header | 4 | `0x02`, `minor`, `0x31`, `flags` |
| `4` | `feed_key` | 32 | Ed25519 `FeedPublicKey` (checked non-zero) |
| end | *Optional TLV trailer* | var | Present iff `flags & 0x01 != 0` |

#### `0x32` `FeedGetReq` (`37 + 8 × count` bytes)

| Offset | Field | Size (B) | Validation / Notes |
|---|---|---:|---|
| `0..4` | Common header | 4 | `0x02`, `minor`, `0x32`, `flags` |
| `4` | `feed_key` | 32 | Ed25519 `FeedPublicKey` (checked non-zero) |
| `36` | `count` | 1 | `1..=5` (`MAX_GET_NUMBERS`) |
| `37` | `numbers` | `8 × count` | `u64-BE` requested post numbers |
| end | *Optional TLV trailer* | var | Present iff `flags & 0x01 != 0` |

#### `0x33` `FeedReply`

| Offset | Field | Size (B) | Validation / Notes |
|---|---|---:|---|
| `0..4` | Common header | 4 | `0x02`, `minor`, `0x33`, `flags` (bit 0: `has_extensions`; **bit 1 `0x02`: `ok`**) |
| `4` | `reply_kind` | 1 | `0x00` Error (`ok == 0`), `0x01` Outcome (`ok == 1`), `0x02` Numbers (`ok == 1`), `0x03` Items (`ok == 1`) |
| `5` | *Body* | var | Depends on `reply_kind` below |
| end | *Optional TLV trailer* | var | Present iff `flags & 0x01 != 0` |

- **`0x00` Error (`ok == 0`):** `err_code (u8: 0x01 generic/internal, 0x02 rate_limited, 0x03 not_available, 0x04 busy, 0x05 bad_request)` + `msg_len (u16-BE, 0..=256)` + `msg (UTF-8)`.
- **`0x01` Outcome (`ok == 1`):** `outcome (u8)`: `0x01` Stored, `0x02` Corrected, `0x03` Retracted, `0x04` Duplicate, `0x05` Conflict, `0x06` Expired, `0x07` Ignored, `0x08` Received.
- **`0x02` Numbers (`ok == 1`):** `count (u8, 0..=192)` + `numbers (u64-BE × count)`.
- **`0x03` Items (`ok == 1`):** `count (u8, 0..=5)` + repeat `count` times: `hops_left (u8, 1..=3) || age_ms (u64-BE) || post_len (u16-BE, 132..=2180) || post (raw FeedPost bytes)`.

---

### 5.7 Mailbox exchange frames (`0x40`–`0x41`, replacing `PWM1`)

#### `0x40` `MailboxHello` (`100` bytes fixed before optional TLV)

| Offset | Field | Size (B) | Validation / Notes |
|---|---|---:|---|
| `0..4` | Common header | 4 | `0x02`, `minor`, `0x40`, `flags` |
| `4` | `label` | 16 | Deposit label UUID (checked non-nil) |
| `20` | `client_key` | 64 | `PublicKey` (`enc[32] || sign[32]`, strict v2 validation) |
| `84` | `nonce` | 16 | Client challenge UUID (checked non-nil) |
| end | *Optional TLV trailer* | var | Present iff `flags & 0x01 != 0` |

#### `0x41` `MailboxBoxed` (`30 + ct_len` bytes before optional TLV)

| Offset | Field | Size (B) | Validation / Notes |
|---|---|---:|---|
| `0..4` | Common header | 4 | `0x02`, `minor`, `0x41`, `flags` |
| `4` | `nonce` | 24 | Fresh random 24-byte nonce |
| `28` | `ct_len` | 2 | `u16-BE` ciphertext length (`18..=32,738`) |
| `30` | `ciphertext` | `ct_len` | Encrypted `MailboxBody` + 16-byte AEAD tag |
| end | *Optional TLV trailer* | var | Present iff `flags & 0x01 != 0` |

*Key and context binding (following decision [Q1](#q1--envelope-and-mailbox-encryption-binding)):*
`key = hkdf_sha256(salt = nonce, ikm = x25519_dh(sender_sec, peer_enc), info = "pathweft/mailbox/exchange/v2", 32)` with `aad = "pathweft/mailbox/exchange/v2\0" (29 B) || label (16 B) || challenge (16 B)`.

*Decrypted `MailboxBody`:* `body_kind (u8) || body_flags (u8, bit 0 = has_extensions) || body || [optional TLV]`:

| `body_kind` | Variant | Exact body fields |
|---|---|---|
| `0x01` | `Challenge` | `session (16 B non-nil UUID)` |
| `0x02` | `Deposit` | `copy_id (16 B non-nil) || hops_after_deposit (1 B, 1..7) || remaining_ms (8 B u64-BE) || sealed_len (2 B, 48..=16,384) || sealed (raw bytes)` |
| `0x03` | `Deposited` | `copy_id (16 B non-nil) || result (1 B: 0x01 Stored, 0x02 Retired, 0x03 Full)` |
| `0x04` | `Pickup` | `has_after (1 B: 0x00 or 0x01) || [after (16 B non-nil UUID if has_after == 0x01)]` |
| `0x05` | `Page` | `has_copy (1 B: 0x00 or 0x01) || deposit_hops (1 B >= 1) || [if has_copy == 0x01: copy_id (16 B) || hops_after_deposit (1 B) || sealed_len (2 B, 48..=16,384) || sealed]` |
| `0x06` | `Saved` | `copy_id (16 B non-nil)` |
| `0x07` | `Released` | `copy_id (16 B non-nil)` |

*Inside `Copy.sealed` (`<= 16,384` bytes, `MAX_SEALED_BYTES`):*
`seal_anonymous(recipient_pk, "pathweft/mailbox/copy/v2\0" (25 B) || label (16 B) || copy_id (16 B) || raw_binary_v2_envelope)`. This drops a maximum 512-byte AppText sealed mailbox copy from `3,647` bytes down to **`813` bytes** (well under `16 KiB`, leaving ample room for future multi-copy or LoRa mailbox deposits).

---

### 5.8 Mailbox account / invite frames (`0x50`–`0x51`, replacing `PMA1`)

#### `0x50` `AccountHello` (`84` bytes fixed before optional TLV)

| Offset | Field | Size (B) | Validation / Notes |
|---|---|---:|---|
| `0..4` | Common header | 4 | `0x02`, `minor`, `0x50`, `flags` |
| `4` | `client_key` | 64 | `PublicKey` (`enc[32] || sign[32]`, strict v2 validation) |
| `68` | `nonce` | 16 | Client challenge UUID (non-nil) |
| end | *Optional TLV trailer* | var | Present iff `flags & 0x01 != 0` |

#### `0x51` `AccountBoxed` (`30 + ct_len` bytes before optional TLV)

Same framing as `0x41` `MailboxBoxed`, using HKDF info `"pathweft/mailbox/account/v2"` and `aad = "pathweft/mailbox/account/v2\0" (28 B) || client_key (64 B) || challenge (16 B)`.

*Decrypted `AccountBody`:* `body_kind (u8) || body_flags (u8) || body || [optional TLV]`:

| `body_kind` | Variant | Exact body fields |
|---|---|---|
| `0x01` | `Challenge` | `session (16 B non-nil UUID)` |
| `0x02` | `Redeem` | `invite_secret (16 raw bytes, non-zero) || label_count (u8, 0..=16) || labels (16 × label_count, distinct non-nil)` |
| `0x03` | `AddLabel` | `label (16 B non-nil)` |
| `0x04` | `RemoveLabel` | `label (16 B non-nil)` |
| `0x05` | `ListLabels` | *(empty)* |
| `0x06` | `Redeemed` | `max_labels (u8) || max_wait_ms (u64-BE) || label_count (u8) || labels (16 × label_count)` |
| `0x07` | `LabelAdded` | `label (16 B non-nil) || count (u8) || max_labels (u8)` |
| `0x08` | `LabelRemoved` | `label (16 B non-nil)` |
| `0x09` | `Labels` | `max_labels (u8) || max_wait_ms (u64-BE) || label_count (u8) || labels (16 × label_count)` |
| `0x0A` | `Error` | `err_code (u8)`: `0x01` `invite_invalid`, `0x02` `already_registered`, `0x03` `label_limit`, `0x04` `relay_full`, `0x05` `label_conflict`, `0x06` `mailbox_unknown`, `0x07` `invalid_request`, `0x08` `storage_error` |

### 5.9 What stays out of scope for Binary Wire v2

These interfaces are local, human-scanned, or already binary, and do **not** change in this specification:
- Local owner control socket JSON (`crates/pathweft-node/src/lib.rs`), app socket JSON, and Android `ContentProvider` (`E-17`, [app-interface.md](app-interface.md)).
- Local BLE `adapter_socket` JSON attach header (`docs/protected-links-spec.md` §7 — never sent over the air).
- Human-readable QR/text cards (`pathweft:contact/2/...`, `pathweft:feed/1/...`, `pathweft:mailbox-invite/1/...`).
- On-disk JSON store containers (`outbox.json`, `inbox.json`, `.mailbox.json`, `following.json`, session files) keep their versioned JSON wrappers; during migration, stored binary v2 envelopes inside them simply encode compactly rather than rewriting the store format wholesale.

---

## 6. Fragmentation and reassembly

### 6.1 Where fragmentation sits (and what it is NOT)

- **Stream links (LAN/TCP, Bluetooth L2CAP) never fragment** at the Pathweft framing layer: TCP and L2CAP already split and reassemble streams internally, and carry up to `32,768`-byte records.
- **Small-MTU datagram links (LoRa)** need fragmentation whenever a single Binary v2 frame exceeds the link's maximum unfragmented payload (`link_mtu - link_crypto_overhead`).
- **Placement: hop-by-hop link layer (decision [Q3](#q3--fragmentation-layer-hop-by-hop-vs-end-to-end), decided by the owner on 4 December 2026 (D-17)).** Fragmentation must not be end-to-end. Each link splits frames only when needed for that radio's MTU and reassembles them at the next hop. Fast Wi-Fi/BLE links pay zero fragmentation overhead, while a LoRa hop adapts to its own regional packet limit.
- **Separate from large-item transfer (`E-8`):** [app-interface.md](app-interface.md) decision 5 plans multi-megabyte end-to-end item transfers with resume and path pacing. Single-frame fragmentation here only transports frames up to `MAX_FRAGMENTED_FRAME_BYTES` over one radio hop.

### 6.2 Deterministic balanced splitting (zero overlap bugs)

Classic protocols carry a byte `offset` per fragment, which forces receivers to handle overlapping or gapped slices. Instead, Pathweft Wire v2 computes every chunk's exact position and size from `(total_len, frag_count, frag_index)` alone:

Suppose a Binary v2 frame of `total_len` bytes exceeds `max_single_payload` on a link whose `Fragment` chunk capacity is `max_chunk` (`link_mtu - link_crypto_overhead - 12`, assuming no outer TLVs on the `Fragment` header):

1. Compute `frag_count = ceil(total_len / max_chunk)`. Reject if `frag_count < 2` or `frag_count > MAX_FRAGMENTS` or `total_len > MAX_FRAGMENTED_FRAME_BYTES`.
2. Split evenly across all pieces:
   ```text
   q = total_len / frag_count       (integer division, >= 1)
   r = total_len % frag_count       (remainder, 0 <= r < frag_count)

   expected_len(i)    = q + 1  if i < r  else q
   expected_offset(i) = i * q + min(i, r)
   ```
3. **Strict receiver checks on every incoming `Fragment` (`0x01`) before touching memory:**
   - Reject if `msg_tag == 0`, `frag_count < 2`, `frag_count > MAX_FRAGMENTS`, `total_len < 2`, `total_len > MAX_FRAGMENTED_FRAME_BYTES`, or `frag_index >= frag_count`.
   - Reject if `chunk_data.len() != expected_len(frag_index)`.
   - Look up `(source_link, msg_tag)`:
     - If already completed recently (bounded completed-tag cache per link), reply with a full `FragAck` bitmap (if enabled) and ignore the duplicate bytes.
     - If an active buffer exists for `(source_link, msg_tag)` with a **different** `(total_len, frag_count)`, reject and drop the malformed fragment without overwriting the active buffer.
     - If `frag_index` was already received in the active buffer, ignore the duplicate (checking exact byte match or keeping first received — rejecting mismatch logs a tamper/collision count).
   - Once all `frag_count` bits are `1`, concatenate pieces `0..frag_count` (exact `total_len` bytes), release the reassembly slot, mark `msg_tag` recently completed, and pass the reassembled Binary v2 frame up to the normal frame dispatcher.

*Why this helps security and memory:* Overlapping-fragment attacks are mathematically impossible, every fragment allocates at most `expected_len(i)` bytes, and the receiver allocates the full `total_len` only up to the link's strict cap.

### 6.3 Authentication before reassembly

On Protected Datagram links (such as LoRa), **every `Fragment` (`0x01`) and `FragAck` (`0x02`) travels inside an authenticated link-layer AEAD record** (see [Section 8.4](#84-lora-stage-4-datagram-radio)). An unauthenticated stranger in radio range fails the link AEAD check at the receiver's door and **cannot consume a single byte of reassembly memory**.

### 6.4 Selective retransmission (`FragAck`, `0x02`)

On half-duplex lossy radios like LoRa, dropping 1 packet out of 5 happens often. With `FragAck` (decision [Q6](#q6--lost-fragment-recovery-on-lora), decided by the owner on 4 December 2026 (D-17)):
- After receiving a burst or after a short gap on an incomplete `msg_tag`, the receiver sends a tiny `FragAck` (`10` bytes for `<= 8` fragments, plus `23` B link crypto = `33` B total) whose bitmap shows exactly which pieces arrived.
- The sender re-transmits **only** the missing `frag_index` pieces (up to `3` retries per missing piece), instead of re-sending the whole message or waiting for the 10-second end-to-end outbox retry.

### 6.5 Fragmentation limits (decided)

Decided by the owner on 4 December 2026 (D-17). Details are in [Section 11](#11-decisions).

- **Maximum fragmented frame size and fragment count (`MAX_FRAGMENTED_FRAME_BYTES`, `MAX_FRAGMENTS`)** on small-MTU links → [Q4](#q4--max-fragmented-frame-size-and-fragment-count-on-lora): `4,096` bytes and `32` fragments on LoRa, while `32,768` bytes stays on LAN/BLE.
- **Reassembly buffer caps and monotonic timeouts** (max concurrent incomplete frames per neighbour, max node-wide, max total RAM, idle/total timeout) → [Q5](#q5--reassembly-buffer-caps-and-monotonic-timeouts): `4` per neighbour, `16` node-wide, `64 KiB` RAM, `30 s` idle / `60 s` total on the monotonic clock. These timeouts may be tuned once Stage 4 radio timing is measured on real boards (H-16); that tuning is a later change to these numbers, not an open question.
- **Selective ACK (`FragAck`) retry count** → [Q6](#q6--lost-fragment-recovery-on-lora): up to `3` retries per missing piece.

---

## 7. Persistent replay handling

### 7.1 What replay attacks mean and what Pathweft already has

A **replay attack** happens when someone records a real encrypted packet off the air and sends the exact same bytes again later (for instance, after your phone or relay restarts). Because the encryption and signature inside the old packet are mathematically valid, a receiver that forgot it already saw that packet could accept it a second time.

An audit of the current codebase shows which layers already resist replay across restarts and where gaps remain:

| Pathweft layer | Current replay check | Survives restart? | Remaining gap |
|---|---|---|---|
| **Protected Links v1** (`link.rs`) | Ephemeral DH keys + `(epoch, counter)` per link | N/A (new session per link) | Needs explicit `seq` + sliding window on LoRa datagrams (§8.4) |
| **Discovery `RouteRequest`** (`discovery.rs`) | Per-contact strictly increasing `u64` counter (`<control>.discovery.json`) | **Yes** | Covered (only counter-loss caveat documented in `discovery-spec.md`) |
| **Relay Mailbox** (`mailbox/store.rs`) | Per-copy `Retired` markers (`32/label`, `1024/relay`, `E-20`) | **Yes** | Covered (bounded eviction lets a dropped marker re-store once, then inbox deduplicates) |
| **Feeds** (`feed.rs`) | Strictly ordered post numbers, tombstones, and eviction `floor` | **Yes** (except clockless restart clears items by design) | Covered |
| **Double Ratchet (`Secure`)** (`ratchet.rs`, `sessions.rs`, `inbox.rs`) | One-time deleted message keys + 8-day skipped-key expiry (`E-23`) + inbox labels | **Yes** | No-hello fallback first flight is still replayable if `Router`/outer check forgets it |
| **Inbox text & AppText** (`inbox.rs`) | Up to `64` retained messages + `1,024` `Forgotten` markers keyed by `(source, id)` (`S-21`) | **Yes** | Single global FIFO of `1,024` markers has no per-contact cap; one noisy contact can push out others |
| **Non-text envelopes** (`Receipt`, `ReceiptRequest`, `Hello`, `SessionReset`, `Redelivery` outer ID) + **`Router.seen`** (`router.rs`) | In-memory FIFO of `1,024` `Uuid`s (`router.rs:5`) | **NO** | **1.** Lost completely on restart. **2.** `Router.seen` keys on bare `Uuid`, not `(source, id)`. **3.** A rebooted relay forwards previously seen manual-route envelopes again. |

### 7.2 Three-layer persistent replay design

#### Layer 1: Link layer (live streams and LoRa datagrams)

- **Stream links (`ProtectedLinks v1`):** Unchanged (`epoch`, `counter` strict increment).
- **Datagram links (LoRa):** Because radio packets can drop or reorder, a datagram link session tracks a **`u32` packet sequence number (`seq`)** with a **64-bit sliding replay window** per direction and epoch. Any packet older than `highest_seq - 63` or already marked in the 64-bit mask is rejected before decryption/reassembly.

#### Layer 2: Endpoint persistent replay store (authenticated envelopes only)

Every endpoint keeps a private, bounded, restart-safe replay file beside its inbox (`mode 0600`, atomic write-sync-rename, same ownership/symlink checks as `inbox.rs` / `outbox.rs`, zeroed/excluded from backups per `R-2` / `A-1`):

1. **Keyed compact entries (privacy + S-21 isolation):**
   Each seen authenticated outer envelope stores a **16-byte keyed digest** instead of raw IDs on disk:
   ```text
   entry_tag = SHA-256("pathweft/replay/v1\0" || at_rest_key || source (32 B) || outer_envelope_id (16 B))[0..16]
   ```
   - Including `source` enforces **S-21**: one contact reusing another contact's UUID produces a different `entry_tag` and can **never** block another contact's envelope.
   - Using `at_rest_key` (`Identity::at_rest_key()`) prevents someone reading only the replay file from learning contact IDs or message IDs.
2. **Record ONLY after authentication succeeds:**
   Matches `Router::confirm_delivery` (`crates/pathweft-core/src/router.rs:125`). Unauthenticated or forged envelopes never enter the replay store, so strangers cannot fill it.
3. **Safe interaction with `ReceiptRequest` and `Redelivery`:**
   - Outer envelope IDs (`packet.id`) of `ReceiptRequest`, `Redelivery`, `Receipt`, `Hello`, `SessionReset`, and plain/first-flight texts are checked against the replay store. An exact replay of an already-processed **outer envelope** is dropped silently.
   - Legitimate recovery (`ReceiptRequest` and `Redelivery`) always mints a **fresh outer envelope UUID** (`docs/inbox.md`). That fresh outer ID passes the outer replay check, and the inner message ID then checks `Inbox`:
     - Retained message → re-sends receipt without showing text twice.
     - Forgotten message → silent, no receipt.
   - *Result:* Replaying an old `ReceiptRequest`, `Redelivery`, `SessionReset`, or no-hello fallback `Secure` envelope after a device reboot can no longer trigger duplicate receipts, duplicate resets, or extra work.
4. **Per-contact fairness and clock-aware expiry:**
   Each entry stores `(contact_index, entry_tag, recorded_at_ms_or_0)` (about 24 bytes in memory / compact JSON or binary on disk). A per-contact cap stops one chatty contact from evicting all other contacts' replay records. Expiry follows the **E-23 / D-13** rule: when the device clock is set (`>= 1 Jan 2025`), entries older than `8` days expire; on clockless hosts, eviction uses the per-contact and global count caps only. The store holds at most `4,096` entries in total and `256` per contact (about `96 KiB`). Decided by the owner on 4 December 2026 (D-17), [Q7](#q7--endpoint-persistent-replay-store-capacity-and-expiry).

#### Layer 3: Forwarding relay transit duplicate cache

- **Fix bare-UUID key (`S-21` parity):** Change `Router.seen` (`crates/pathweft-core/src/router.rs`) from `HashSet<Uuid>` to **`(NodeId, Uuid)`** (or a keyed 16-byte digest of `(source, id)`). A malicious sender can no longer suppress another contact's packet at a relay by guessing or sniffing its envelope UUID.
- **Honest security boundary (stated plainly):** On manual routes, a transit relay **cannot** verify `Envelope.ciphertext` (it lacks the endpoint keys), and on discovered `DiscHop` routes a relay cannot see `Envelope.id` at all (`DiscHop` relies on link AEAD + E-5 per-label `100/s` burst `200` rate limits). Transit duplicate filtering therefore protects bandwidth and prevents routing loops, rather than providing cryptographic authentication.
- **Persistence across relay restarts:** Writing to flash/SD card on every forwarded packet wears out Raspberry Pi SD cards and ESP32 flash and hurts latency. Dedicated relays and LoRa nodes must save a snapshot of the `1,024` transit digests (about `16 KiB`) on clean shutdown and every `5` minutes if it has changed. Phones and laptops keep the transit cache in RAM only. Writing to disk on every forwarded packet is not allowed. Decided by the owner on 4 December 2026 (D-17), [Q8](#q8--forwarding-relay-transit-duplicate-cache-persistence).

---

## 8. How Binary v2 fits each link

```text
+-------------------------------------------------------------------------+
| Pathweft Core (pathweft-core): Binary Wire v2 encode / decode / validate|
| Envelopes (0x10), Discovery (0x20..24), Feeds (0x30..33),               |
| Mailbox (0x40..41), Account (0x50..51)                                  |
+---------------------+----------------------------+----------------------+
                      |                            |
        Stream links (MTU >= 32 KiB)    Small datagram links (LoRa)
        (no Pathweft fragmentation)     (hop-by-hop Fragment 0x01 / Ack 0x02)
                      |                            |
     +----------------+----------------+           v
     |                                 |    LoRa Protected Datagram
     v                                 v    (ProtectedLinks v1 handshake
LAN / TCP                         BLE L2CAP  + 23 B seq/AEAD wrapper)
ProtectedLinks v1 DATA            Raw pipe         |
(19 B record overhead)            (pathweft-ble /  v
[or legacy 4 B len during          BleRawPipe)    LoRa Radio Adapter
 transition]                      (0 adapter       (T-Beam / XIAO SX1262)
                                   crypto changes)
```

### 8.1 LAN / TCP

- **Framing:** Inside `ProtectedLinks v1`, Binary v2 frames travel directly inside encrypted `DATA` (`0x01`) records (`2` B `ct_len` + `1` B `0x01` + Binary v2 bytes + `16` B tag). No extra 4-byte TCP length header is added inside `DATA`. During transition (`protected_links: false`), legacy TCP sends `[u32-BE length] || [Binary v2 bytes]`.
- **Dispatch:** On the responder's first `DATA` record (or legacy frame), `pathweft-node` checks byte 0 (`0x02`) and byte 2 (`frame_type`):
  - `0x30..=0x33` → Feed handler (replaces `PWF1` ASCII match)
  - `0x40..=0x41` → Mailbox exchange handler (replaces `PWM1` ASCII match)
  - `0x50..=0x51` → Mailbox account handler (replaces `PMA1` ASCII match)
  - `0x10`, `0x20..=0x24` → Persistent node link (manual envelopes & discovery)
- **Fragmentation:** Off. Frames up to `32,768` bytes (`MAX_FRAME_BYTES`) travel intact.

### 8.2 Bluetooth LE (L2CAP)

- **Adapter impact: ZERO changes to `pathweft-ble` or Android `BleRawPipeBridge.kt`.** Both adapters already run in zero-crypto raw-pipe mode over `adapter_socket`, copying up to `8,192`-byte chunks between the Unix socket and the L2CAP channel (`docs/protected-links-spec.md` §7). Legacy `pathweft-ble` bridge code also passes up to `32,768`-byte opaque frames without parsing them (`crates/pathweft-ble/src/bridge.rs`).
- **Advertising:** The 31-byte BLE advertising packet and scan response (`docs/android-ble.md`) stay completely untouched.
- **Performance gain:** Shrinking a 512-byte text envelope from ~3.5 KB to ~708 bytes and a `Redelivery` from ~13.8 KB to ~839 bytes directly cuts Bluetooth radio air time, power draw, and timeout pressure on multi-hop BLE relays (like the Pi Zero W).
- **Fragmentation:** Off (L2CAP is an ordered byte stream).

### 8.3 Protected Links v1

- **Zero breaking changes to `crates/pathweft-core/src/link.rs`:**
  - The 3-message handshake (`34` / `178` / `145` bytes) stays identical.
  - Transport records (`DATA 0x01`, `REKEY 0x02`, `CLOSE 0x03`, deterministic nonce, `65,536` records / `64 MiB` clockless rekey) stay identical.
- **Byte-0 clean coexistence:** Inside a decrypted `DATA` record, byte 0 of Binary v2 (`0x02`) is always distinct from JSON (`0x7B` `'{'`) and legacy ASCII prefixes (`0x50` `'P'`).
- **Why Protected Links v1 does NOT negotiate Binary v2 inside `Msg 1`:** `ResponderHandshake::accept` (`crates/pathweft-core/src/link.rs:406`) strictly rejects any `Msg 1` whose `flags` byte (`msg1[1]`) is not `0x00`. Therefore, Binary v2 uses a clean opt-in config rollout and byte-0 dual-accept instead of altering Protected Links v1's handshake bytes (see [Section 9](#9-migration-plan-from-todays-encoding) and decision [Q9](#q9--migration-mechanism-from-json-v1-to-binary-v2), decided by the owner on 4 December 2026 (D-17)).

### 8.4 LoRa (Stage 4 datagram radio)

Following `docs/protected-links-spec.md` §2 ("Scope note for future datagram radios"):

1. **Link handshake fits in 1 LoRa packet per flight:**
   Protected Links v1's exact messages (`Msg 1 = 34 B`, `Msg 2 = 178 B`, `Msg 3 = 145 B`) all fit inside a single 200-byte LoRa packet without fragmentation!
   - *Design note for Stage 4:* On a lossy half-duplex radio, `Msg 1` / `Msg 2` / `Msg 3` may include a tiny datagram handshake wrapper (e.g., 2-byte temporary `link_tag` + handshake step number) and retransmit rules, reusing the exact `InitiatorHandshake` / `ResponderHandshake` cryptography and transcript hashes from `crates/pathweft-core/src/link.rs`.
2. **Datagram Protected Record (`23` bytes fixed overhead per packet):**
   ```text
   ver_type (1 B: version + datagram record type)
   || link_tag (2 B: identifies active link session on shared channel)
   || seq (4 B u32-BE: monotonic counter, checked against 64-bit sliding replay window)
   || aead_ciphertext (payload + 16 B XChaCha20-Poly1305 tag)
   ```
   - `aad = ver_type || link_tag || seq` (7 bytes).
   - Nonce (24 bytes, never sent on wire): `dir_byte (1 B) || 0x00 × 11 || epoch (u32-BE, 4 B) || seq (u64-BE, 8 B)` (reuses the same deterministic nonce idea as `link.rs`, shortened `epoch` to `u32` + `seq` in 4 B on the wire).
   - At `MTU = 200` B, unfragmented data capacity is **`177` B**, and per-fragment chunk capacity (`177 - 12`) is **`165` B**.
   - At `MTU = 255` B, unfragmented data capacity is **`232` B**, and per-fragment chunk capacity (`232 - 12`) is **`220` B**.
3. **Adapter attach extension (future Stage 4):**
   `AdapterAttach` (`docs/protected-links-spec.md` §7) can add `"kind": "lora"` (cost higher than BLE, e.g., to be decided in Stage 4) and an optional `"mtu": 200..255` field (requiring `"adapter": 2` or additive handling). Airtime caps (short ~15 s and rolling-hour limits) and regional frequency rules live in the Stage 4 LoRa spec once hardware facts (`PENDING.md` H-16) are checked.

---

## 9. Migration plan from today's encoding

All existing v1 JSON wire structs (`Envelope`, discovery `Frame`, `PWF1`, `PWM1`, `PMA1`) use `#[serde(deny_unknown_fields)]`, and `ProtectedLinks v1` rejects non-zero `Msg 1` flags. A clean staged rollout modelled on [protected-links-spec.md](protected-links-spec.md) §10 avoids breaking existing lab devices:

### Phase 1 — Pure core implementation & verification (zero wire change)
- Build Binary Wire v2 codecs (`Envelope`, `Payload`, `Inner`, `Discovery`, `Feed`, `Mailbox`, `Account`), the fragmentation/reassembly state machine, and the persistent replay store inside `crates/pathweft-core` (pure, no clocks, no I/O).
- Build `scripts/binary_wire_reference.py` and golden test vectors (`docs/binary-wire-vectors.json`) and fuzz all decoders with `cargo-fuzz`.
- Existing network behaviour, configs, and files remain 100% untouched.

### Phase 2 — Dual-accept in `pathweft-node`, send JSON v1 by default
- Add `binary_wire: bool` (default `false` with `#[serde(default)]`, matching `protected_links`) to node `Config` and Android `Settings`.
- **Inbound:** `pathweft-node` inspects byte 0 on every network frame (inside `ProtectedLink DATA` and legacy TCP, plus `DiscHop` payloads) and dispatches:
  - `0x02` → Binary Wire v2 decoder
  - `0x50` (`PWF1` / `PWM1` / `PMA1`) or `0x7B` (`{`) → existing JSON v1 decoder
- **Outbound:** While `binary_wire: false`, nodes keep sending JSON v1 exactly as today, while already understanding Binary v2 replies/messages from upgraded peers.
- **Local stores (`outbox.json`, `inbox.json`, `.mailbox.json`):** Increment store versions additively only when holding a Binary v2 record, keeping all existing v1 files loading unchanged and never silently clearing or overwriting state (matching `identity-v2-spec.md` and `inbox.md` rules). Note: a node using `Envelope` Binary v2 needs recipient support (or dual-format outbox) so `binary_wire` is enabled together across testing peers in Phase 3.

### Phase 3 — Opt-in verification across lab hardware
- Turn `binary_wire: true` on across Mac, Linux, Raspberry Pi Zero W, Android emulator, Pixel 9a, and Moto g52 (over both LAN and BLE with `protected_links: true`).
- Verify manual routes, discovery, forward secrecy (`Hello`, `Secure`, `SessionReset`, `Redelivery`), relay mailbox (`0x40`/`0x41` and `0x50`/`0x51`), feeds (`0x30`–`0x33`), and mixed v1/v2 relay tests.

### Phase 4 — Default-on & retire JSON v1 wire format (before Stage 4 LoRa)
- Once every platform passes Phase 3 and owner approves (mirroring `D-4` for Protected Links), set `binary_wire` default to `true` and remove legacy JSON v1 **network** frame parsers/encoders (local control socket JSON, app socket JSON, and Android `ContentProvider` remain unchanged).
- LoRa firmware and adapters implement **Binary Wire v2 only** — never JSON v1.

---

## 10. Test vectors and verification plan (to write later)

When E-6 moves from design to implementation, build these tests and vectors (matching [protected-links-spec.md](protected-links-spec.md) §10 and [groups-membership-spec.md](groups-membership-spec.md) §11):

1. **Independent pure-Python reference & committed golden vectors:**
   - `scripts/binary_wire_reference.py` (Python standard library + existing pure-Python crypto helpers from `scripts/ratchet_reference.py` / `scripts/link_reference.py`) generating `docs/binary-wire-vectors.json` from fixed labelled SHA-256 seeds.
   - Rust unit tests assert **byte-for-byte** equality against every vector across macOS, Linux, Raspberry Pi Zero W (ARMv6), and Android JNI.
2. **Round-trip vectors for every message variant & exact byte counts:**
   - All 8 `Envelope` `Payload` types (including 512 ASCII bytes, 512 control characters, steady & first-flight `Secure`, `Redelivery`), all 5 `Inner` types, all 5 Discovery frames, all 4 Feed frames (verifying `FeedPost` bytes remain untouched), all Mailbox `0x40`/`0x41` bodies, and all Account `0x50`/`0x51` bodies.
   - Assert every measured size in Section 2.3.
3. **Compatibility & versioning tests (`D-11 K3`, `D-7`):**
   - Frame with `minor_version = 1` + unknown optional TLV (`tag = 0x05`) is accepted by a `minor_version = 0` endpoint and forwarded verbatim by a relay (only `remaining_hops` decrements).
   - Frame with unknown critical TLV (`tag = 0x81`) is rejected cleanly by a `minor_version = 0` endpoint without tearing down a persistent link.
   - Unsorted TLV tags (`[0x05, 0x03]`), duplicate TLV tags (`[0x03, 0x03]`), and `FLAG_HAS_EXTENSIONS` with `ext_count == 0` are rejected.
   - Unknown `major_version = 0x03` is rejected at an endpoint while still forwarded verbatim inside `DiscHop.sealed`.
   - Byte-0 separation: `0x02` is cleanly distinguished from `0x00`, `0x01`, `0x50`, and `0x7B`.
4. **Strict decoding & fuzzing:**
   - Truncation at every byte offset, 1 trailing byte, length > max before allocation, non-canonical/all-zero keys, invalid Ed25519 points, nil UUIDs, invalid UTF-8, invalid `AppChannel`, reserved `flags` bits non-zero.
   - New `cargo-fuzz` targets in `fuzz/` covering every Binary v2 decoder and the reassembler.
5. **Fragmentation & reassembly tests:**
   - Exact balanced chunk math across boundary payload lengths (`2`, `165`, `166`, `167`, `219`, `340`, `893`, `2,195`, `4,096`) and MTUs (`64`, `200`, `255`).
   - Out-of-order delivery, duplicate fragments, `FragAck` selective recovery of 1 missing piece out of 5, conflicting `(total_len, frag_count)` rejection, wrong `chunk_data.len()` rejection, per-neighbour and node-wide cap enforcement, and monotonic timeouts.
6. **Persistent replay tests:**
   - Surviving restart across `Receipt`, `ReceiptRequest`, `Hello`, `SessionReset`, `Redelivery`, and plain/no-hello `Secure` envelopes.
   - Same UUID from two contacts accepted (`S-21`).
   - Forged/unauthenticated envelopes never enter the store and never push out valid entries.
   - Fresh outer-ID `ReceiptRequest` / `Redelivery` still generates a receipt for a retained inbox message, and stays silent for a forgotten message.
   - Per-contact fairness cap stops one noisy contact from evicting others; 8-day clock-set expiry vs clockless count-only fallback; relay snapshot persistence without per-packet writes.
7. **Mutation checks:**
   - Removing AAD header fields, disabling TLV sort checking, skipping fragment chunk-length checks, or removing per-contact replay caps must each fail a named test.

---


## 11. Decisions

The owner answered all ten design questions on 4 December 2026 (PENDING D-17) and accepted each recommendation. The rules below are normative: where the rest of this document describes the same point, it must match. Each decision keeps its question number so older links still work. The full question history (options considered) is in `work/e6-binary-encoding-draft-2026-12-04.json`.

### Detail and reasons

#### Q1 — Envelope and mailbox encryption binding
*Decided by the owner on 4 December 2026 (D-17).*

**Rule.** Binary v2 envelopes and mailbox messages must use `x25519_dh` + `hkdf_sha256` + `XChaCha20-Poly1305-IETF` (`aead_encrypt` / `aead_decrypt`, all already wrapped in `crates/pathweft-core/src/crypto.rs`). The `domain`, `major`, `minor`, `id`, `source`, `destination`, and any immutable outer TLVs must be bound in the AAD, with no repeated header fields inside the plaintext (zero extra bytes).

**Why.** Saving 82–98 bytes per envelope lets short plain texts (`141` B), receipts (`145` B), `Hello`s (`169` B), and `SessionReset`s (`170` B) fit in **1** 200-byte LoRa packet. It uses only existing libsodium wrappers already vector-tested in `crypto.rs` and `ratchet.rs`.

#### Q2 — Relay forwarding of unknown future `major` versions on manual routes
*Decided by the owner on 4 December 2026 (D-17).*

**Rule.** Within `major == 2`, manual-route relays must forward any `minor_version` and any unknown TLV trailer verbatim. A bare manual-route `Envelope` with `major > 2` must be dropped by a relay. Future major versions cross relays through `DiscHop`, whose `sealed` contents relays never read. The first 85 bytes of the envelope are not frozen across major versions.

**Why.** Discovered paths (`DiscHop`) are the intended normal path and already forward any inner version untouched. Freezing 85 bytes across every future major version would prevent changing address sizes or hop layouts in a future `v3`, while `minor_version` and TLVs already give unlimited additive growth inside `v2`.

#### Q3 — Fragmentation layer (hop-by-hop vs end-to-end)
*Decided by the owner on 4 December 2026 (D-17).*

**Rule.** Fragmentation is hop-by-hop at the link layer. Each slow link splits only when needed for its own MTU and reassembles at the next device. It is not end-to-end.

**Why.** LAN and Bluetooth L2CAP have 32 KiB streams and never pay LoRa fragment headers or per-fragment loss delays. A LoRa hop can recover a single dropped fragment locally instead of sending the whole frame across earlier hops again, and link-MTU differences stay isolated (for example, a 255-byte hop meeting a 200-byte hop).

#### Q4 — Max fragmented frame size and fragment count on LoRa
*Decided by the owner on 4 December 2026 (D-17).*

**Rule.** On small-MTU links such as LoRa, `MAX_FRAGMENTED_FRAME_BYTES = 4,096` and `MAX_FRAGMENTS = 32`. `MAX_FRAME_BYTES = 32,768` is unchanged on LAN and Bluetooth.

**Why.** Under Binary v2, a 512-byte text envelope (`643` B), a `Secure` first flight (`762` B), a `Redelivery` (`893` B), a `DiscHop` (`864` B), a mailbox deposit (`888` B), and a maximum `2,180`-byte feed post (`2,195` B = `14` fragments at 200 B) all fit inside `4,096` bytes (`25` fragments at 200 B, `19` at 255 B). `32,768` bytes on LoRa would take about 200 packets and minutes of airtime; bulk transfers belong in `E-8`.

#### Q5 — Reassembly buffer caps and monotonic timeouts
*Decided by the owner on 4 December 2026 (D-17).*

**Rule.** A receiver may hold at most `4` incomplete frames per neighbour, `16` node-wide, and `64 KiB` of reassembly memory in total. An incomplete frame is dropped after `30 s` without a new piece or `60 s` in total, measured on the monotonic clock. These timeouts may be tuned after Stage 4 radio timing is measured on real boards (H-16).

**Why.** Sixteen `4,096`-byte slots cap memory at `64 KiB` (small for the Pi Zero W and workable for the ESP32-S3), `4` per neighbour stops one peer from filling the table, and monotonic timeouts work on clockless devices.

#### Q6 — Lost-fragment recovery on LoRa
*Decided by the owner on 4 December 2026 (D-17).*

**Rule.** Lost pieces are recovered by hop-by-hop selective acknowledgement (`FragAck`, `0x02`), with up to `3` retries per missing piece. There is no forward error correction.

**Why.** Re-sending only 1 dropped piece of a 5-piece text or 14-piece feed post avoids wasting 4× to 14× airtime, costs one 10-byte `FragAck`, and adds no constant parity overhead.

#### Q7 — Endpoint persistent replay store capacity and expiry
*Decided by the owner on 4 December 2026 (D-17).*

**Rule.** The replay store keeps 16-byte keyed digests of `(source, outer_envelope_id)`: at most `4,096` in total and `256` per contact (about `96 KiB`). Entries expire after `8` days when the device clock is set (`>= 1 Jan 2025`). On clockless hosts only the count limits apply (E-23, D-13).

**Why.** Keying by `(source, id)` keeps S-21 isolation, the per-contact cap stops one contact from evicting others, and `8` days covers the 7-day maximum packet and mailbox lifetime while matching E-23's skipped-key retention.

#### Q8 — Forwarding relay transit duplicate cache persistence
*Decided by the owner on 4 December 2026 (D-17).*

**Rule.** Dedicated relays and LoRa nodes must save a snapshot of the `1,024` `(source, id)` transit digests (about `16 KiB`) on clean shutdown and every `5` minutes if it has changed. Phones and laptops keep the cache in RAM only. No per-packet disk writes.

**Why.** Per-packet disk writes wear out Pi SD cards and ESP32 flash and slow forwarding, while a 16 KiB snapshot every 5 minutes closes most reboot replay windows on fixed relays.

#### Q9 — Migration mechanism from JSON v1 to Binary v2
*Decided by the owner on 4 December 2026 (D-17).*

**Rule.** Nodes dual-accept on byte 0 (`0x02` vs `{` / `PWF1` / `PWM1` / `PMA1`) behind a `binary_wire: false` config switch during testing, as in the Protected Links v1 rollout (`D-4`). The default is flipped to `true`, and the JSON v1 network formats retired, only after every lab platform passes and the owner approves ([Section 9](#9-migration-plan-from-todays-encoding)). There is no per-link capability negotiation inside the Protected Links handshake.

**Why.** Protected Links v1 rejects non-zero `Msg 1` flags today (`link.rs:406`), and a simple switch suits a small lab fleet without adding handshake complexity or a downgrade attack surface.

<a id="q10--discovery-routerequest-size-on-lora"></a>
#### Q10 — Discovery `RouteRequest` size on ~200 B LoRa
*Decided by the owner on 4 December 2026 (D-17).*

**Rule.** The existing security-reviewed `206`-byte `RouteRequest.sealed` box stays unchanged, so `DiscRouteRequest` is `265` bytes and fragmentation sends it as `2` LoRa packets at 200 B and at 255 B MTU.

**Why.** Shrinking `sealed` by 32 bytes (`265` → `233` B) would still take `2` packets at both MTUs (`177` B and `232` B unfragmented) while changing an already reviewed and fuzzed cryptographic box.

### Still open

One point is not decided. It is decided when E-6 is built: whether relays are told a per-message hops-left value on discovered paths (from E-16). See [Open item: hops-left on discovered paths](#open-item-hops-left-on-discovered-paths).

### Decisions list

Decided by the owner on 4 December 2026 (D-17), each as recommended.

| ID | Topic | Decision |
|---|---|---|
| **Q1** | Envelope / mailbox crypto header binding | AAD: `x25519` + `hkdf` + `XChaCha20-Poly1305`, outer header bound in the AAD (`pathweft/box/v2`). |
| **Q2** | Future `major > 2` on manual routes | Relays forward any `minor` and unknown TLVs within `major == 2`; bare `major > 2` is dropped; future majors travel in `DiscHop`. |
| **Q3** | Fragmentation layer | Hop-by-hop at the link layer. |
| **Q4** | Max fragmented frame and fragment count | `4,096` bytes and `32` fragments on LoRa; `32,768` bytes stays on LAN and BLE. |
| **Q5** | Reassembly limits and timeouts | `4` per neighbour, `16` node-wide, `64 KiB`, `30 s` idle / `60 s` total (monotonic). |
| **Q6** | Lost-fragment recovery | Hop-by-hop `FragAck`, up to `3` retries per missing piece. |
| **Q7** | Endpoint replay store | `4,096` total, `256` per contact, `8`-day expiry when the clock is set, count-only on clockless hosts. |
| **Q8** | Relay transit cache persistence | Snapshot of `1,024` digests on shutdown and every `5` min when changed, on relays and LoRa nodes; RAM-only on phones and laptops. |
| **Q9** | Migration | Dual-accept on byte 0 behind a `binary_wire: false` switch. |
| **Q10** | `RouteRequest` size on LoRa | Keep the `206`-byte `sealed`; `2` LoRa packets. |
| *Open* | Hops-left on discovered paths (E-16) | Decided when E-6 is built. |
