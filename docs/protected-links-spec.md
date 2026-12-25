# Protected radio and LAN links — technical specification

Status, 22 November 2026: **phases 1 to 4 are implemented and verified** on macOS, Linux, the Android emulator and physical Android phones (a Pixel 9a and a Moto g52, each as the middle of a Mac, phone, Linux Bluetooth LE relay), behind the `protected_links` switch, which is **on by default since E-41 (14 December 2026, built, waiting for review; stage one of phase 5)**; the owner can still switch it off and there is no automatic fallback to unprotected links. Legacy links are not removed (phase 5 stage two, D-4). Evidence is listed under [staged rollout](#staged-rollout-order). Not done: the Raspberry Pi Zero W runtime check, a run with the router's WAN unplugged, and phase 5 (default on); see [PENDING.md](../PENDING.md).

Plain-language summary: today, Pathweft encrypts message contents end to end between sender and recipient, while the outer envelope, routing frames, mailbox headers, and feed exchanges travel unprotected over Bluetooth LE and local networks. Protected links wrap every hop-to-hop connection (Bluetooth LE, LAN/TCP, and later streams) in an authenticated, encrypted link session with brand-new temporary keys per connection. Bystanders on the radio or local Wi-Fi see only scrambled bytes and cannot inject fake frames; personal devices stay anonymous to neighbours, while devices explicitly marked as public relays prove their published identity key; and once enabled, a device refuses unprotected links with no silent downgrade.

Related documents: [protocol](protocol.md), [sessions](sessions.md) (end-to-end forward secrecy, a separate layer), [discovery specification](discovery-spec.md), [identity v2 specification](identity-v2-spec.md), [Bluetooth LE link proof](ble-link.md), [Android BLE](android-ble.md), and [relays and storage](relays-and-storage.md).

---

## 1. Accepted owner decisions and design constraints

### Owner decisions (21 November 2026)

1. **Goal — fresh temporary keys per link, with public relays proving their key.**
   - Every new link connection derives fresh ephemeral session keys so passive listeners see only encrypted traffic and cannot inject or alter frames on an active link.
   - **Personal devices** (phones, laptops, default role) do **not** prove a permanent identity on links: they stay anonymous to neighbours and active radio probers. Because relaying is open by default, an active attacker on an anonymous link learns no more than an ordinary unverified relay already sees.
   - **Public relays** (explicitly configured infrastructure nodes such as a Pi relay) prove their published Identity v2 key during the handshake so peers configured with that relay's key know they reached the real relay.
   - **Shared network password (PSK):** deferred as a possible optional extra on top of this protocol later; not part of v1 so open relaying stays open.

2. **Downgrade policy — refuse unprotected links once enabled (no automatic fallback).**
   - While protected links are built and rolled out across macOS, Linux, Raspberry Pi, and Android, the feature starts behind an explicit config switch (`protected_links`, default `false`) so existing setups continue working until each device is updated.
   - Once `protected_links` is `true` on a device, it **never** falls back to unprotected frames: any peer that fails to speak Protected Links v1 is rejected immediately.
   - Once all platforms support it, protected links become the only link mode and the legacy switch is removed.

### Constraints honored

- **Open relaying by default:** any node can still relay without pre-shared passwords or per-neighbour pairing.
- **No stable identifiers on the radio:** personal devices reveal no node ID, no static public key, and no fixed link fingerprint, even to an active scanner/prober that initiates connections in radio range.
- **No wall clocks:** devices like the Raspberry Pi Zero W have no battery-backed real-time clock, so handshakes and key rotation use transcript hashes, counters, and byte/record volume instead of timestamps.
- **Relay credit compatibility:** nothing in this link layer prevents endpoints from exchanging unlinkable pairwise relay-credit identities inside the encrypted link later ([discovery](discovery.md)).
- **Pure core, I/O at the edge:** protocol state lives in `pathweft-core` with zero sockets or platform APIs; `pathweft-node` owns the network/adapter I/O.
- **Existing crypto crates only:** reuses primitives already wrapped and RFC-tested in `crates/pathweft-core/src/crypto.rs` (`libsodium-sys-stable =1.24.5`) plus `sha2` (`0.10`). No new cryptographic dependencies or custom cipher mathematics.
- **Preserve message size limits:** keeps the 32 KiB (32,768-byte) inner frame bound and 24,000-byte discovery hop bound intact (`docs/protocol.md`).

### Stated limits (what this does NOT change)

- **Relays still see what they see today:** an on-path relay still sees routing labels, frame sizes, timing, and (on manually configured routes) sender/destination node IDs.
- **Traffic analysis on the air:** frame sizes (within 17 bytes) and send timing remain observable on the radio/LAN; constant-size padding or cover traffic is not part of v1.
- **OS-level Bluetooth addresses:** macOS and Linux advertise fixed hardware Bluetooth addresses at the OS controller layer; Pathweft hides identities at the Pathweft layer only.
- **Phones never pin or prove a key (security review N-1, by design):** the Android app keeps `public_relay` off and never sets an expected peer, so on a phone Protected Links stops passive listeners and blind injection only. An active attacker who sits between a phone and its neighbour can still act as an uninvited relay, as described next; payloads stay protected end to end.
- **Anonymous links vs. active MITM:** when neither side verifies a pinned public relay key, an active attacker in radio range who sits between two personal devices can act as an uninvited relay (the same visibility as an open relay; end-to-end payloads remain protected).

---

## 2. Architecture: where link protection lives

### Chosen design: stream session in `pathweft-node`, raw-pipe BLE adapters

Protected Links v1 runs inside `pathweft-core` (pure state machine) and `pathweft-node` (async I/O) on **persistent bidirectional byte streams**:

```text
LAN / TCP link:
  node A ═════════════ ProtectedLink over persistent TCP ═════════════ node B

Bluetooth LE link:
  node A ── 0600 Unix raw pipe ── adapter A ══ BLE L2CAP ══ adapter B ── 0600 Unix raw pipe ── node B
         (local only, plaintext   (no crypto)   (encrypted   (no crypto)   (local only, plaintext
          over private socket)                   bytes)                   over private socket)
```

- **LAN / TCP links:** instead of opening a new TCP connection for every single frame, `pathweft-node` keeps one persistent `ProtectedLink` TCP stream per active neighbour/destination address (plus short-lived protected streams for one-shot `PWM1` mailbox and `PWF1` feed exchanges).
- **Bluetooth LE links:** `pathweft-ble` (Linux/Pi BlueZ and macOS CoreBluetooth) and Android `BleTransport.kt` stop parsing or framing Pathweft messages altogether. They connect to `pathweft-node`'s private `0600` Unix domain socket (`adapter_socket`) and become pure bidirectional byte pipes forwarding raw L2CAP stream bytes. All handshakes, encryption, rekeying, and identity proofs execute inside `pathweft-node`.

### Why two alternative placements were rejected

| Alternative | Why it was rejected |
|---|---|
| **Put link crypto inside `pathweft-ble` + Android Kotlin/JNI** | (1) Duplicates crypto and session code across three places (`pathweft-node` for TCP, `pathweft-ble` for Linux/macOS BLE, Kotlin/JNI for Android BLE); (2) forces `pathweft-ble` to link libsodium and read the node's private identity seed to prove `public_relay` keys; (3) leaves the local loopback TCP hop between `pathweft-ble` and `pathweft-node` unencrypted, which would either leave local traffic readable or require a dangerous plaintext exemption on `127.0.0.1`. |
| **Keep one-way frame bridges (`bridge.rs` / `BleFrameBridge.kt`) and encrypt frames in `pathweft-node`** | (1) Inbound frames from the remote bridge arrive on fresh loopback TCP connections with ephemeral source ports, so the node cannot tell which L2CAP channel delivered a frame without plaintext link IDs on the air; (2) discovery `hello`s or handshakes cannot bind cleanly before encrypted traffic starts; (3) direct TCP `PWM1` mailbox and `PWF1` feed exchanges would remain unprotected or need a second mechanism. |

**Benefits of the chosen design:**
1. **One implementation:** all handshake, AEAD framing, rekeying, and downgrade checks live once in `pathweft-core` and `pathweft-node`.
2. **Zero crypto in adapters:** `pathweft-ble` and Android `BleTransport.kt` hold zero keys and zero cryptographic code; they remain tiny transport shims.
3. **Zero plaintext on loopback:** nothing unencrypted ever touches TCP loopback (`127.0.0.1`), and `pathweft-node`'s TCP listener needs no loopback exemption.
4. **Uniform coverage:** protects manual-route envelopes, discovery frames, direct `PWM1` mailbox TCP exchanges, and `PWF1` feed TCP exchanges under one protocol.
5. **Exact link binding & instant loss detection:** every inbound frame belongs unambiguously to the persistent stream it came from; an L2CAP drop immediately closes the Unix pipe, tearing down the session and zeroizing its keys.

### Inner protocol dispatch over an established `ProtectedLink`

Once the handshake finishes, both sides send and receive inner application payloads as encrypted `DATA` records (1–32,768 bytes each, identical in content to today's frame bodies in `crates/pathweft-node/src/node.rs`). On the responder side, the **first** decrypted `DATA` record determines the stream's mode:

1. **Feed exchange (prefix `PWF1`):** responder calls `feeds.serve_frame` and returns one `DATA` reply record (`feednet::Reply`), then sends `CLOSE` and closes the stream.
2. **Direct mailbox exchange (prefix `PWM1`):** responder and initiator run the existing multi-message `mailbox::protocol` exchange (`Challenge` → `Deposit`/`Pickup` → `Deposited`/`Page` → `Saved`/`Released`) as successive `DATA` records over that single `ProtectedLink` stream, then send `CLOSE`. (Discovered-path mailbox exchanges continue to travel as `Hop` datagrams inside persistent `ProtectedLink` neighbour links unchanged.)
3. **Persistent node link (anything else — legacy `Envelope` or discovery `Frame`):** stream enters full-duplex frame mode and carries any number of `Envelope` and discovery `Frame` payloads in both directions until `CLOSE`, transport EOF, or error.

### Scope note for future datagram radios (LoRa)

Protected Links v1 targets reliable, ordered byte streams (TCP/LAN, internet TCP, BLE L2CAP, future Wi-Fi Direct). Future lossy datagram radios such as LoRa (~200–255 byte MTUs, dropped/reordered packets) are out of scope for v1; in the LoRa milestone they will either run under a thin fragmentation/reliability layer or define a datagram profile with explicit sequence numbers and a replay window reusing the same handshake cryptography.

---

## 3. Cryptographic primitives

Every operation reuses primitives already implemented, bound, and RFC-verified in `crates/pathweft-core/src/crypto.rs` (`libsodium-sys-stable =1.24.5`) plus `sha2` (`0.10`):

| Role | Primitive | Existing wrapper / binding | Standard |
|---|---|---|---|
| Ephemeral key agreement | X25519 (with all-zero shared-secret refusal) | `x25519_public`, `x25519_dh` (`crypto_scalarmult_base`, `crypto_scalarmult`) | RFC 7748 |
| Public-relay proof | Ed25519 detached signatures + subgroup point check | `Identity::sign`, `PublicKey::verify`, `valid_signing_public` (`crypto_sign_*`, `crypto_core_ed25519_is_valid_point`) | RFC 8032 |
| Transcript hash | SHA-256 | `sha2::Sha256` | FIPS 180-4 |
| Key derivation & rekey | HKDF-SHA256 | `hkdf_sha256` (`crypto_kdf_hkdf_sha256_extract`, `crypto_kdf_hkdf_sha256_expand`) | RFC 5869 |
| Record & auth AEAD | XChaCha20-Poly1305-IETF (24-byte nonce, 16-byte tag) | `aead_encrypt`, `aead_decrypt` (`crypto_aead_xchacha20poly1305_ietf_*`) | draft-irtf-cfrg-xchacha |
| Ephemeral randomness | CSPRNG | `random_fill` (`randombytes_buf`) | libsodium |

**Why XChaCha20-Poly1305-IETF + HKDF-SHA256 instead of `crypto_secretstream`:** `aead_encrypt`/`aead_decrypt` and `hkdf_sha256` are already wrapped, memory-safe, and vector-tested in `crypto.rs` with zero extra `unsafe` C-struct state bindings, and can be verified byte-for-byte with an independent standard-library Python reference script (matching `docs/forward-secrecy-spec.md`).

**Key separation:** public-relay handshake signatures use the **Ed25519 signing half** (`sign` bytes 32..64) of Identity v2, never the X25519 envelope half, with dedicated domain strings.

---

## 4. Handshake specification (byte-exact, 1-RTT)

The connection initiator is **`I`** (the dialer, e.g., outbound TCP client or BLE Central) and the responder is **`R`** (the listener, e.g., inbound TCP server or BLE Peripheral). Either `I`, `R`, both, or neither may be configured as a public relay (`public_relay = true`). This symmetry matters because a public Pi relay acting as BLE Central can initiate a link to an anonymous Android BLE Peripheral and still prove its identity to the phone.

### Notation and constants

- `||` denotes byte concatenation. Integer encodings (`u16`, `u64`) are big-endian.
- `ZERO32`: 32 bytes of `0x00`. `ZERO128`: 128 bytes of `0x00`.
- `DH(sk, pk)`: X25519 scalar multiplication; returns an error immediately if libsodium returns non-zero OR the 32-byte result equals `ZERO32` (blocks small-order/all-zero keys).
- `SHA256(m)`: 32-byte SHA-256 digest.
- `HKDF(salt, ikm, info, len)`: RFC 5869 HKDF-SHA256 extract-then-expand producing `len` bytes.
- `AEAD_ENC(key, nonce, aad, pt)`: XChaCha20-Poly1305-IETF returning `ciphertext || 16-byte tag`. `AEAD_DEC` verifies and returns plaintext or an error.
- `SIGN(id, domain, msg)`: calls `Identity::sign(domain, msg)`, which signs `domain || 0x00 || msg` with `id`'s Ed25519 signing key and returns 64 bytes (`docs/identity-v2-spec.md`).
- `VERIFY(pub_bytes_64, domain, msg, sig)`: parses `pub_bytes_64 = enc (32) || sign (32)` strictly (refuses all-zero `enc` and checks `valid_signing_public(sign)` so small-order or non-canonical Ed25519 points fail), then verifies `sig` over `domain || 0x00 || msg`.

**Domain and HKDF info strings** (exact ASCII bytes, no trailing NUL except where `0x00` is explicitly written):

| Constant | Value |
|---|---|
| `LINK_VERSION` | `0x01` |
| `H1_DOMAIN` | `"pathweft/link/h1/v1"` |
| `HS_R_INFO` | `"pathweft/link/hs-r/v1"` |
| `AUTH_R_DOMAIN` | `"pathweft/link/auth-r/v1"` |
| `H2_DOMAIN` | `"pathweft/link/h2/v1"` |
| `HS_I_INFO` | `"pathweft/link/hs-i/v1"` |
| `AUTH_I_DOMAIN` | `"pathweft/link/auth-i/v1"` |
| `H3_DOMAIN` | `"pathweft/link/h3/v1"` |
| `KEYS_INFO` | `"pathweft/link/keys/v1"` |
| `REKEY_INFO` | `"pathweft/link/rekey/v1"` |

### Handshake flow

```text
Initiator (I)                                                Responder (R)
-------------                                                -------------
sk_I <- random(32)
e_I  <- X25519_pub(sk_I)

--- Msg 1 (34 bytes): 0x01 || 0x00 || e_I -----------------> Check len==34, ver==0x01,
                                                             flags==0x00, e_I!=ZERO32.
                                                             sk_R <- random(32)
                                                             e_R  <- X25519_pub(sk_R)
                                                             dh   <- DH(sk_R, e_I)
                                                             h1   <- SHA256(H1_DOMAIN || 0x00 || msg1 || 0x01 || e_R)
                                                             (k_hs_R, n_hs_R) <- HKDF(h1, dh, HS_R_INFO, 56)
                                                             auth_R (129B) <- mode + pad/proof
                                                             enc_auth_R (145B) <- AEAD_ENC(k_hs_R, n_hs_R, h1, auth_R)
                                                             h2   <- SHA256(H2_DOMAIN || 0x00 || h1 || enc_auth_R)

<-- Msg 2 (178 bytes): 0x01 || e_R || enc_auth_R -----------

Check len==178, ver==0x01, e_R!=ZERO32.
dh <- DH(sk_I, e_R)
h1 <- SHA256(H1_DOMAIN || 0x00 || msg1 || 0x01 || e_R)
(k_hs_R, n_hs_R) <- HKDF(h1, dh, HS_R_INFO, 56)
auth_R <- AEAD_DEC(k_hs_R, n_hs_R, h1, enc_auth_R)
Validate auth_R & check expected_peer BEFORE sending Msg 3!
h2 <- SHA256(H2_DOMAIN || 0x00 || h1 || enc_auth_R)
(k_hs_I, n_hs_I) <- HKDF(h2, dh, HS_I_INFO, 56)
auth_I (129B) <- mode + pad/proof
enc_auth_I (145B) <- AEAD_ENC(k_hs_I, n_hs_I, h2, auth_I)
h3 <- SHA256(H3_DOMAIN || 0x00 || h2 || enc_auth_I)
(k_I2R, k_R2I) <- HKDF(h3, dh, KEYS_INFO, 64)

--- Msg 3 (145 bytes): enc_auth_I -------------------------> (k_hs_I, n_hs_I) <- HKDF(h2, dh, HS_I_INFO, 56)
--- [optional pipelined encrypted DATA records] -----------> auth_I <- AEAD_DEC(k_hs_I, n_hs_I, h2, enc_auth_I)
                                                             Validate auth_I & check expected_peer.
                                                             h3 <- SHA256(H3_DOMAIN || 0x00 || h2 || enc_auth_I)
                                                             (k_I2R, k_R2I) <- HKDF(h3, dh, KEYS_INFO, 64)
                                                             Only now accept/send DATA records.
```

Because `I` sends `Msg 3` immediately followed by its first encrypted `DATA` record(s) without waiting for another round trip from `R`, link establishment adds **one round trip (1 RTT)** total.

### Exact message encodings and rules

#### Message 1 (`I → R`, 34 bytes fixed)

```text
version (1 byte = 0x01) || flags (1 byte = 0x00) || e_I (32 bytes)
```

- `flags` is reserved for future extensions (such as an optional shared-network-password mode); in v1 `flags` MUST be `0x00`.
- `R` checks `msg1[0] == 0x01`, `msg1[1] == 0x00`, and `msg1[2..34] != ZERO32`. Any mismatch (including a legacy `0x00` first byte) fails immediately and closes the stream without sending Message 2.

#### Message 2 (`R → I`, 178 bytes fixed)

```text
version (1 byte = 0x01) || e_R (32 bytes) || enc_auth_R (145 bytes)
```

1. `R` generates fresh `sk_R` (`random_fill(32)`), derives `e_R = x25519_public(sk_R)`, and computes `dh = DH(sk_R, e_I)`.
2. `h1 = SHA256(H1_DOMAIN || 0x00 || msg1 || 0x01 || e_R)` (32 bytes).
3. `hs_r = HKDF(salt = h1, ikm = dh, info = HS_R_INFO, 56)`; `k_hs_R = hs_r[0..32]`, `n_hs_R = hs_r[32..56]`.
4. `auth_R` plaintext (**129 bytes fixed** in both modes, so observers cannot distinguish a public relay from an anonymous device by packet length):
   - **Anonymous (`public_relay == false`):** `0x00 || ZERO128` (`1 + 128 = 129` bytes).
   - **Public relay (`public_relay == true`):** `0x01 || R_pub (64 bytes: enc || sign) || sig_R (64 bytes)` (`1 + 64 + 64 = 129` bytes), where `sig_R = SIGN(R_identity, AUTH_R_DOMAIN, h1 || R_pub)`.
5. `enc_auth_R = AEAD_ENC(k_hs_R, n_hs_R, aad = h1, pt = auth_R)` (`129 + 16 = 145` bytes).
6. `h2 = SHA256(H2_DOMAIN || 0x00 || h1 || enc_auth_R)` (32 bytes).

**Checks at `I` on receiving Message 2:**
1. Verify length is 178, `msg2[0] == 0x01`, and `e_R != ZERO32`.
2. Compute `dh = DH(sk_I, e_R)`, `h1`, `(k_hs_R, n_hs_R)`, and decrypt `auth_R = AEAD_DEC(k_hs_R, n_hs_R, aad = h1, enc_auth_R)`.
3. Inspect `auth_R[0]`:
   - `0x00` (anonymous): verify `auth_R[1..129] == ZERO128`. Set `peer_identity = None`.
   - `0x01` (public relay): parse `R_pub = auth_R[1..65]` strictly (`enc != ZERO32`, `valid_signing_public(sign)`), verify `VERIFY(R_pub, AUTH_R_DOMAIN, h1 || R_pub, auth_R[65..129])`. Set `peer_identity = Some(R_pub)`.
   - Any other mode byte, non-zero padding in mode `0x00`, invalid key, or bad signature: abort immediately, zeroize secrets, and close the stream **without sending Message 3**.
4. **Pinned public-relay check:** if `I`'s link/route/mailbox config specifies `expected_peer == Some(pk)`, require `peer_identity == Some(pk)` **before** sending Message 3 or any `DATA`. On mismatch, abort immediately, close the stream, and emit `link_auth_failed`.

#### Message 3 (`I → R`, 145 bytes fixed)

```text
enc_auth_I (145 bytes)
```

1. `(k_hs_I, n_hs_I)` is split from `HKDF(salt = h2, ikm = dh, info = HS_I_INFO, 56)` (`k_hs_I = [0..32]`, `n_hs_I = [32..56]`).
2. `auth_I` plaintext (**129 bytes fixed**):
   - **Anonymous (`public_relay == false`):** `0x00 || ZERO128`.
   - **Public relay (`public_relay == true`):** `0x01 || I_pub (64 bytes) || sig_I (64 bytes)` where `sig_I = SIGN(I_identity, AUTH_I_DOMAIN, h2 || I_pub)`.
3. `enc_auth_I = AEAD_ENC(k_hs_I, n_hs_I, aad = h2, pt = auth_I)` (`129 + 16 = 145` bytes).
4. `h3 = SHA256(H3_DOMAIN || 0x00 || h2 || enc_auth_I)` (32 bytes).

**Checks at `R` on receiving Message 3:**
1. Decrypt `enc_auth_I` with `(k_hs_I, n_hs_I)` and `aad = h2`, parse `auth_I` using the identical strict rules (requiring `0x00` + `ZERO128`, or `0x01` + valid `I_pub` + valid `AUTH_I_DOMAIN` signature over `h2 || I_pub`).
2. If `R` has `expected_peer == Some(pk)` configured for this link/slot, require `peer_identity == Some(pk)`.
3. **Gate:** `R` MUST NOT process any `DATA` record or emit `link_up` / `LinkUp` until Message 3 succeeds.

#### Traffic key derivation and secret zeroization

Both sides derive:
```text
okm = HKDF(salt = h3, ikm = dh, info = KEYS_INFO, 64)
k_I2R = okm[0..32]   // I encrypts with k_I2R; R decrypts with k_I2R
k_R2I = okm[32..64]  // R encrypts with k_R2I; I decrypts with k_R2I
```
Immediately after deriving `k_I2R` and `k_R2I`, both sides zeroize `sk_I`, `sk_R`, `dh`, `k_hs_R`, `n_hs_R`, `k_hs_I`, `n_hs_I`, and `okm`.

### Peer-role combinations

| Initiator (`I`) | Responder (`R`) | Outcome |
|---|---|---|
| Personal (`public_relay = false`) | Personal (`public_relay = false`) | Both anonymous (`peer_identity = None`); fresh link encryption + frame integrity. |
| Personal (`public_relay = false`) | Public relay (`public_relay = true`) | `I` stays anonymous; `R` proves `R_pub`; `I` verifies `expected_peer` if pinned (e.g., phone → Pi relay). |
| Public relay (`public_relay = true`) | Personal (`public_relay = false`) | `I` proves `I_pub`; `R` stays anonymous; `R` verifies `expected_peer` if pinned (e.g., Pi BLE Central → Android Peripheral). |
| Public relay (`public_relay = true`) | Public relay (`public_relay = true`) | Mutual public-relay authentication (`I` proves `I_pub`, `R` proves `R_pub`). |

**Why identity proof lives inside encrypted `enc_auth_*`:** active scanners that do not possess a pinned relay key only reveal an anonymous ephemeral `e_I`, whereas the relay reveals its public identity `R_pub` only after deriving the handshake encryption key. (An active scanner that initiates a full handshake *does* receive `R_pub`, which is expected because a public relay intentionally publishes its identity so contacts and callers can find and verify it; a personal device never sends `0x01` and therefore reveals zero static bits to any active prober.)

---

## 5. Transport record framing and clockless rekeying

After the handshake completes, the stream carries a sequence of independent encrypted records in each direction (`I → R` under `k_I2R`, `R → I` under `k_R2I`).

### Wire layout and bounds

```text
ct_len (u16-BE, 2 bytes) || ciphertext_and_tag (ct_len bytes)
```

Plaintext inside `ciphertext_and_tag` is:
```text
record_type (1 byte) || payload (0..=32,768 bytes)
```

| Record type | Byte | Payload length | `ct_len` range | Meaning |
|---|---|---|---|---|
| `DATA` | `0x01` | `1..=32,768` | `18..=32,785` | One inner Pathweft frame (`Envelope`, discovery `Frame`, `PWM1`, or `PWF1`) |
| `REKEY` | `0x02` | `0` | `17` | Advance this direction's key epoch |
| `CLOSE` | `0x03` | `0` | `17` | Authenticated graceful link close |

- **Strict framing check before allocation:** any `ct_len < 17` or `ct_len > 32_785` aborts immediately before allocating the record buffer, zeroizes keys, and closes the stream.
- After decrypting, validate `(record_type, payload.len())` strictly: `DATA` requires `1..=32_768` bytes; `REKEY` and `CLOSE` require `0` bytes; any unknown `record_type` aborts immediately and zeroizes keys.

### Deterministic 24-byte AEAD nonce (never sent on the wire)

```text
dir_byte (1 byte) || 0x00 × 7 || epoch (u64-BE, 8 bytes) || counter (u64-BE, 8 bytes)
```

- `dir_byte` is `0x00` for `I → R` (`k_I2R`) and `0x01` for `R → I` (`k_R2I`).
- Initial state on both directions after handshake: `epoch = 0`, `counter = 0`.
- Each encrypted record uses `(epoch, counter)` with `aad = ct_len.to_be_bytes()` (the exact 2-byte record header), then increments `counter += 1`.
- Because `dir_byte`, `epoch`, and `counter` uniquely identify every record ever encrypted on the link, nonces never repeat across directions, records, or epochs, and zero nonce bytes are sent on the wire.

### Clockless rekeying (`REKEY`)

Each direction rekeys independently without consulting any clock:

1. **Automatic trigger:** immediately **after** encrypting and sending a `DATA` record when either:
   - `epoch_data_records >= 65_536`, OR
   - `epoch_data_bytes >= 67_108_864` (64 MiB of inner plaintext),
   the sender encrypts and sends one `REKEY` record (`0x02`, empty payload) under the current `(key, epoch, counter)`.
2. **Hard overflow guard:** the sender MUST refuse to encrypt any `DATA` record if `counter >= u64::MAX - 1` or `epoch == u64::MAX`, closing the link fail-closed.
3. **Key transition (identical on sender after `REKEY` write and receiver after `REKEY` decrypt):**
   ```text
   new_key = HKDF(salt = old_key, ikm = [0x01], info = REKEY_INFO, 32)
   zeroize(old_key)
   epoch += 1
   counter = 0
   epoch_data_records = 0
   epoch_data_bytes = 0
   ```
4. **Anti-spam guard:** a receiver MUST reject two consecutive `REKEY` records with zero `DATA` records between them (prevents a peer from burning CPU with empty `REKEY` floods), closing the stream and zeroizing keys.

### Graceful shutdown (`CLOSE`) vs. truncation

- When closing cleanly (end of `PWF1`/`PWM1` exchange or node shutdown), the sender transmits a `CLOSE` record (`0x03`, empty payload) and stops writing.
- On decrypting `CLOSE`, the receiver knows all peer records up to that point were received without truncation, marks the stream cleanly closed, zeroizes its keys, and closes the socket.
- If the underlying TCP/Unix/L2CAP stream reaches EOF **without** a valid `CLOSE` record, the session is treated as an unclean drop (`link_aborted`) and keys are zeroized immediately.

### Size and overhead accounting

- **Inner frame limit:** unchanged at **32,768 bytes** (`wire::MAX_FRAME_BYTES`, `discovery::MAX_FRAME_BYTES`).
- **Discovery hop limit:** unchanged at **24,000 bytes** (`MAX_SEALED_HOP_BYTES`).
- **Maximum protected wire record:** `2 (ct_len) + 1 (type) + 32,768 (payload) + 16 (tag) = 32,787 bytes`, vs. `4 + 32,768 = 32,772 bytes` for legacy framing — **+15 bytes** per frame net, with **zero** reduction to any Pathweft payload, outbox, mailbox, or discovery size bound in [size_bounds.rs](../crates/pathweft-node/src/size_bounds.rs).

---

## 6. Downgrade prevention and legacy disambiguation

When `protected_links: true` is enabled on a node:

1. **Zero fallback:** every outbound connection runs Protected Links v1; every inbound connection on `listen` (including `127.0.0.1`) and `adapter_socket` requires Protected Links v1. Unprotected peers are refused immediately.
2. **Clean fail-closed byte-0 separation:**
   - Legacy Pathweft frames begin with a 4-byte `u32-BE` length in `1..=32,768` (`0x00000001..=0x00008000`), so **byte 0 is always `0x00`**.
   - Protected Links v1 Message 1 begins with `version = 0x01`, so **byte 0 is always `0x01`**.
   - **New initiator → old responder:** the old responder reads `0x01...` as a length `>= 16,777,216 > 32,768` and rejects at once without waiting for 16 MB.
   - **Old initiator → new responder:** the new responder sees byte 0 is `0x00 != 0x01` on Message 1 and rejects at once without waiting for 34 bytes.
   - Neither side ever hangs waiting on a mismatched stream.

---

## 7. Local adapter attach protocol (`pathweft-ble` & Android)

When `protected_links: true`, local stream link adapters (`pathweft-ble` on Linux/Pi/macOS and `BleTransport.kt` on Android) connect to `pathweft-node`'s private Unix domain socket (`adapter_socket`, directory and socket mode `0600` on desktop, app-private `filesDir` socket on Android; checked against symlinks and foreign ownership just like `control_socket`).

1. Once an L2CAP channel connects (or is accepted), the adapter opens a Unix domain stream to `adapter_socket` and sends **one local attach header** (`u32-BE` length `1..=1024` + JSON, **never transmitted over the air**):
   ```json
   {
     "adapter": 1,
     "role": "initiator",
     "kind": "ble",
     "slot": "127.0.0.1:47101",
     "expected_peer": null
   }
   ```
   - `adapter`: integer `1` (strict; unknown fields rejected).
   - `role`: `"initiator"` (`connect` / L2CAP dialer) or `"responder"` (`serve` / L2CAP listener).
   - `kind`: `"ble"` or `"other"` (matches `DiscoveryLinkKind`).
   - `slot`: opaque local slot name (e.g., `"ble-0"` or an existing route address string) used for `LinkUp`/`LinkDown` and manual route matching.
   - `expected_peer`: optional 128-hex `PublicKey` if the local operator pinned a specific public relay on that BLE adapter.
2. Immediately after writing the attach header, the adapter enters raw bidirectional copy (`tokio::io::copy_bidirectional` in Rust; paired stream copy threads in Kotlin) between the Unix socket and the L2CAP channel, with the same bounded chunking and 10 s write-stall watchdog already hardened in [bridge.rs](../crates/pathweft-ble/src/bridge.rs) and [BleFrameBridge.kt](../android/app/src/main/java/org/estudely/pathweft/BleFrameBridge.kt).
3. `pathweft-node` validates the attach header, starts the `ProtectedLink` handshake as `role` over that Unix stream, and only once the handshake succeeds binds `slot` as an active link (sending `LinkUp` to discovery if enabled and making it usable by manual routes). When the handshake fails or the stream closes, `pathweft-node` tears down the binding (`LinkDown`), closes the Unix socket (which causes the adapter to close the L2CAP channel), and zeroizes all session keys.

4. **A question after the end (E-40, 16 December 2026).** The node may close a link because its neighbour has another one to us ([discovery](discovery-spec.md), "One Bluetooth link per neighbour"). To the adapter that looks like any other end. An adapter that dials by itself, as the Android app does, would dial the same neighbour again. So it may open one more connection to `adapter_socket` and send `{"adapter": 1, "ended": "<slot>"}` in the form of the attach header. The node answers in the same form with `{"also_on": "<slot of the other link>"}`, or `null`, and closes the connection. The node remembers the answer until the slot is used again. The app does not dial that advertiser while the link on the named slot is open. Nothing of this goes over the air.

**Migration note:** while `protected_links` is `false`, adapters can keep the existing loopback frame bridge; during Phase 3–4 implementation, `pathweft-ble` and `BleTransport.kt` gain raw-pipe attach mode selected when `--adapter-socket` (or `protected_links: true` on Android) is active.

---

## 8. Configuration, link pooling, and resource bounds

### Configuration additions

All new fields default off/none with `#[serde(default)]` so existing saved config files on macOS, Linux, Raspberry Pi, and Android load unchanged. The one exception is `protected_links`: since E-41 it is **on when the field is absent** (an explicit `false` is kept, and the written config always names it), so an old file that never named it now runs Protected Links:

| Location | Field | Type & default | Meaning |
|---|---|---|---|
| `Config` / Android `Settings` | `protected_links` | `bool` (default `true` since E-41; an explicit `false` keeps legacy links) | Require Protected Links v1 on all inbound/outbound links; refuse unprotected peers. |
| `Config` | `public_relay` | `bool` (default `false`) | Prove this node's Identity v2 key during link handshakes. **Explicitly decoupled from `relay`**, because `relay` defaults to `true` on personal phones and laptops that must stay anonymous. Android leaves `public_relay` hard-coded `false` unless an explicit infrastructure relay mode is added later. |
| `Config` | `adapter_socket` | `Option<PathBuf>` (default `None`) | Private `0600` Unix socket where local raw-pipe BLE adapters attach when `protected_links` is `true`. |
| `Route` & `DiscoveryLink` | `expected_peer` | `Option<PublicKey>` (default `None`) | Optional pinned public-relay identity required from that peer during handshake. For direct `PWM1` mailbox TCP connections (`PickupConfig`), `pathweft-node` automatically enforces `expected_peer = Some(pickup.relay.public_key)`. |

### Persistent TCP link pooling and concurrency bounds

- Outbound TCP links (discovery links and manual `routes`) maintain at most **1 active pooled `ProtectedLink` per `(SocketAddr, expected_peer)`** with bounded outbound frame queue (`32` frames); if `expected_peer` mismatches or a link breaks, the old link is dropped and zeroized immediately.
- One-shot `PWM1` (mailbox) and `PWF1` (feeds) direct TCP exchanges run their own short-lived `ProtectedLink` handshake, complete their exchange inside the existing `8 s` exchange timeout, send `CLOSE`, and close.

| Resource | Bound | Purpose |
|---|---|---|
| Concurrent pending handshakes | `16` inbound TCP, `16` outbound TCP, `8` local adapter (separate budgets) | Keeps unauthenticated half-open handshakes from starving established links; strangers reaching `listen` can only use the inbound budget (security review SR-3, 22 Nov 2026) |
| Concurrent inbound protected TCP handlers | `32` max (same `MAX_NETWORK_HANDLERS` as legacy mode; when they are full, a protected connection is closed, while legacy mode stops accepting and lets the kernel queue new connections, E-11) | Bounds sockets held between handshake and first record or during a one-shot `PWF1`/`PWM1`/`PMA1` exchange (security review SR-1) |
| Handshake I/O timeout | `2 s` (LAN/TCP), `10 s` (BLE raw pipe) | Matches existing node LAN and BLE write bounds (`bridge.rs`) |
| Concurrent established persistent links | `32` inbound TCP, `32` outbound TCP, `16` local adapter (separate budgets) | Bounds memory and open descriptors (Raspberry Pi Zero W has 512 MB RAM); idle inbound links from strangers cannot block the node's own outbound or Bluetooth adapter links (security review SR-2, 22 Nov 2026) |
| Held inbound protected TCP links per remote IP address | `4` max (loopback exempt) | One stranger cannot fill the inbound budget; loopback peers are local processes (security review, 22 Nov 2026) |
| First record on an inbound protected TCP link | Must parse as a Pathweft frame (`Envelope` or discovery `Frame`), or be `PWF1`/`PWM1`/`PMA1` | Anything else closes the link at once, holding no slot. A valid first frame is always processed; if no slot is free (inbound budget or per-address cap), the link is then closed, so one-shot senders such as receipts still get through (security review, 22 Nov 2026) |
| Outbound frame queue per persistent link | `32` frames | Bounds per-link memory under radio stalls |
| Auto-rekey threshold (per direction) | `65,536` `DATA` records or `64 MiB` plaintext | Clockless key rotation limiting ciphertext per session key |
| Minimum / maximum record ciphertext (`ct_len`) | `17..=32,785` bytes | Enforced before allocation |

**Raspberry Pi Zero W (ARMv6) footprint:** each established link holds two 32-byte direction keys, two `(epoch, counter)` pairs, and one frame buffer (~33 KiB peak per active link, < 3 MiB worst case across all 80 links). Ephemeral X25519 + one optional Ed25519 sign/verify runs once at link setup rather than per packet.

---

## 9. Who learns what (threat and observer matrix)

| Observer / attacker | Learns | Does NOT learn |
|---|---|---|
| **Passive radio or Wi-Fi eavesdropper** | Encrypted bytes; handshake sizes (`34 / 178 / 145`); encrypted record sizes (`ct_len`, within +15 bytes of legacy framing); timing; OS-level Bluetooth MAC address on Mac/Linux. | Envelope IDs, node IDs (even on manual routes), discovery link codes/labels/`req` IDs, `PWM1` mailbox labels/nonces, `PWF1` feed keys, payloads, or whether a peer is a personal device or a public relay. |
| **Active scanner / prober against a personal device (`public_relay = false`)** | Only a fresh random ephemeral `e_I` or `e_R` and encrypted `0x00 \|\| ZERO128`. | Any static public key, node ID, or persistent Pathweft identifier across connections. |
| **Active scanner / prober against a public relay (`public_relay = true`)** | The relay's intentionally published `PublicKey` and a fresh handshake signature. | Anything about other links, stored mailbox copies, or contacts. |
| **Active MITM on an anonymous link (no `expected_peer`)** | Can intercept and act like an unverified relay (labels, sizes, timing, manual-route IDs). | End-to-end message contents, `Secure` ratchet plaintext, or any non-public device's identity. |
| **Active MITM on a pinned public relay (`expected_peer = Some(pk)`)** | Blocked at Message 2 before Message 3 or any `DATA` is sent (cannot forge `R_pub`'s Ed25519 signature over `h1 \|\| R_pub`). | Any `DATA` record, mailbox label, feed query, or Message 3 payload. |
| **Active frame injector, modifier, re-orderer, replayer, or truncator on a live link** | Connection aborts immediately on first failed AEAD check or missing `CLOSE`. | Ability to inject forged discovery `hello`s/`route_*` frames, replay a frame on the link, or silently truncate a stream. |
| **Downgrade attacker pretending to be an old build** | Connection refused at byte 0 (`0x00 != 0x01`) when `protected_links: true`. | Plaintext frames or metadata. |
| **Attacker who later steals a public relay's long-term identity key** | Future impersonation until key rotation. | Traffic on past recorded links (ephemeral-ephemeral DH gives link forward secrecy). |
| **Attacker who dumps process RAM mid-session** | Current epoch key only (until next rekey / link close). | Traffic from earlier rekey epochs (old keys are overwritten via one-way HKDF and zeroized) or handshake ephemeral `sk_I`/`sk_R`/`dh` (already zeroized). |

---

## 10. Library API, verification plan, and staged rollout

### Pure core module (`crates/pathweft-core/src/link.rs`, implemented)

Following `crates/pathweft-core/src/ratchet.rs` and `discovery.rs`:
- **No sockets, no threads, no system clocks.**
- Explicit `Role` (`Initiator`, `Responder`), `LinkAuthConfig { identity: Option<...>, public_relay: bool, expected_peer: Option<PublicKey> }`, and explicit `fresh_secret: [u8; 32]` supplied by the caller.
- Pure state transitions:
  - `InitiatorHandshake::start(config, fresh_secret) -> Result<(Self, [u8; 34]), LinkError>`
  - `ResponderHandshake::accept(config, msg1: &[u8; 34], fresh_secret) -> Result<(Self, [u8; 178]), LinkError>`
  - `InitiatorHandshake::finish(self, msg2: &[u8; 178]) -> Result<(LinkSession, [u8; 145], Option<PublicKey>), LinkError>`
  - `ResponderHandshake::finish(self, msg3: &[u8; 145]) -> Result<(LinkSession, Option<PublicKey>), LinkError>`
  - `LinkSession::seal_data(&mut self, frame: &[u8]) -> Result<Vec<u8>, LinkError>` (handles automatic `REKEY` scheduling via `take_pending_rekey()` or returns a `Vec<Vec<u8>>` batch of `[data_record, optional_rekey_record]`)
  - `LinkSession::seal_close(&mut self) -> Result<Vec<u8>, LinkError>`
  - `LinkSession::open_record(&mut self, ciphertext: &[u8]) -> Result<LinkEvent, LinkError>` (`Data(Vec<u8>)`, `Rekeyed`, `Closed`)
- Every key buffer uses `zeroize::Zeroizing` / `ZeroizeOnDrop`.

### Required tests and cross-check reference

1. **Independent pure-Python reference (`scripts/link_reference.py`) + committed JSON test vectors:** computes `Msg 1`, `Msg 2`, `Msg 3`, `k_I2R`, `k_R2I`, `DATA` records, `REKEY` transition, and `CLOSE` independently (using the pure-Python primitives already validated for `ratchet_reference.py` / `identity_v2_reference.py`) and asserts byte-identical outputs in Rust unit tests across all 4 role combinations.
2. **Mandatory unit and integration tests:**
   - All 4 `(public_relay, public_relay)` combinations; verify personal-device transcripts differ completely on every connection and contain zero bytes of `PublicKey` or `NodeId`.
   - `expected_peer` match vs. mismatch (including wrong public relay key and anonymous peer when a public relay was expected), verifying `I` aborts before generating/sending `Msg 3`.
   - Tampering tests: flip every byte position in `Msg 1`, `Msg 2`, `Msg 3`, and transport records; invalid `flags`, non-zero padding in `0x00` auth mode, low-order X25519 keys, small-order / non-canonical Ed25519 keys, wrong signature domain.
   - Downgrade tests: legacy frame rejected at byte 0 by `ProtectedLink` responder; `Msg 1` rejected cleanly by legacy node `wire::read_bytes` without hanging.
   - Record state tests: out-of-order / replayed / truncated record failure; automatic `REKEY` at `65,536` records and `64 MiB` (tested with small test-only overrides plus threshold boundary unit tests); refusal of two consecutive `REKEY` records with zero `DATA` between them; clean `CLOSE` vs. abrupt EOF detection.
   - Zeroization check: serialized/dropped `LinkSession` and completed handshake structs retain no ephemeral secret or prior-epoch key.
   - Node integration tests: A → B → C manual and discovered forwarding, `PWM1` mailbox (with `expected_peer` mismatch test), `PWF1` feeds, and local Unix `adapter_socket` raw-pipe attach + drop + reconnect over `protected_links: true`.

### Staged rollout order

Test counts as recorded in the cited reports: the workspace suite passed 589 of 589 on the M1 and 596 of 596 on the Linux box (including 26 BlueZ `pathweft-ble` library tests); `ControlUiTest` passed on the emulator (15 tests) and the Moto g52 (16 tests).

1. **Phase 1 — `pathweft-core/src/link.rs` + Python reference vectors (done; Pi native run open):** pure state machine, `Zeroizing` + `Drop` zeroization, unit tests, and Android NDK `.so` unresolved-symbol check (`arm64-v8a` / `x86_64`); Pi ARMv6 cross-build succeeded and native Pi execution waits on Pi hardware availability.
2. **Phase 2 — `pathweft-node` TCP links + `adapter_socket` (`protected_links: false` default at the time; on by default since E-41, verified on M1, `office-linux` x86_64, and Tailscale; Pi runtime over loopback 14/14 twice on 3 December 2026, Pi radio open):** persistent outbound TCP pool, inbound `ProtectedLink` listener + `PWF1`/`PWM1`/`PMA1` dispatch, Unix raw-pipe attach server, workspace integration tests, `scripts/protected_links_demo.py` (14/14 on M1 and Linux), and M1↔`office-linux` Tailscale TCP check (5/5).
3. **Phase 3 — `pathweft-ble` raw-pipe mode (implemented; Linux BlueZ unit tests, ARMv6 Pi cross-build, bidirectional live M1↔`linux-workstation`, and two-channel Mac-as-relay BLE L2CAP passed; Pi runtime open):** added `--adapter-socket` / `--slot` / `--expected-peer` mode across `bridge.rs`, `bluez.rs`, and `macos.rs`/`macos_peripheral.rs` with zero crypto changes; fixed the BlueZ `BT_CONNECT` `ENOTCONN` early-return race in `bluez::wait_le_connected` so Linux Central waits for `BT_SNDMTU` readiness (`BT_CONNECTED`) or fails fast when `peer_addr` drops into `BT_CLOSED`; all `26` Linux BlueZ `pathweft-ble` lib tests (including `3` `wait_until_le_connected_*` regressions) + `3` bin tests passed on `office-linux`; `PathweftBLE.app` (unchanged consent grant) and `pathweft-ble` passed `scripts/ble_protected_links_demo.py` **10/10 twice** across Phase A (`linux-workstation` Peripheral ↔ M1 Central, 9/9) and Phase B (`PathweftBLE.app serve` ↔ Linux Central, 4/4 consecutive cycles with zero `ENOTCONN` errors; [initial report](../work/protected-links-ble-m1-workstation-2026-11-22.json), [fix report](../work/protected-links-ble-mac-periph-fix-2026-11-22.json)); and two-channel Mac-as-relay `scripts/ble_mac_relay_protected_demo.py` (`Linux A↔Mac B↔Linux C`, A/C sharing `linux-workstation`) passed **9/9 twice** ([mac relay report](../work/ble-mac-relay-protected-2026-11-22.json)); native Pi radio checks remain open (the physical three-platform chain was done in phase 4).
4. **Phase 4 — Android raw-pipe mode + settings switch (verified on M1, Android 17 emulator `pw37`, physical Pixel 9a, and de-Googled Moto g52; Pi Zero W open):** `protected_links` switch (opt-in then, on by default since E-41) + `0600 adapter.sock` (`public_relay` hard-coded `false`), zero-crypto `BleRawPipeBridge.kt`, `BleTransport.listenProtected`, `"Protect radio and LAN links"` switch (`R.id.protected_links_enabled`), Kotlin JVM tests (`BleRawPipeBridgeTest`), dual-ABI `.so`/APK/lint builds, `ControlUiTest` on Android 17 emulator `pw37` (`OK (15 tests)` including `c2`) and de-Googled Moto g52 (`LineageOS 24` / Android 17, `OK (16 tests)`), `scripts/android_protected_links_demo.py` (`pw37` ↔ Linux, 22/22 passed; [report](../work/protected-links-linux-android-2026-11-22.json)), real 3-platform Bluetooth LE L2CAP `scripts/ble_pixel_relay_protected_demo.py` on **Pixel 9a** (`Mac M1 ↔ Pixel 9a ↔ Linux workstation`, 9/9 twice; [pixel relay report](../work/ble-pixel-relay-protected-2026-11-22.json)), and real 3-platform BLE L2CAP relay on de-Googled **Moto g52** (`Mac M1 ↔ Moto g52 ↔ Linux workstation`, 9/9 twice with `--dismiss-swipe-lock`; [moto relay report](../work/ble-moto-g52-relay-protected-2026-11-22.json)). Not done: Raspberry Pi Zero W native runtime, a WAN-disconnected run and screen-off/Doze checks (see [PENDING.md](../PENDING.md)).
5. **Phase 5 — Flip default and remove legacy mode (split in two by owner decision D-47 question 4, 14 December 2026).** **Stage one, E-41, built (waiting for review):** `protected_links` is on by default in the desktop config and in the Android settings (and Android "Find routes automatically" is on by default with it, D-49); the owner can switch it off; no automatic fallback; a saved explicit `false` is kept. A phone run with the new default is still owed. **Stage two, removing legacy links, not done and still D-4:** the text below is its original plan. Earlier status: Status 23 Nov 2026: Android with the switch on is covered by phase 4 (both phones, 9/9 twice, plus `ControlUiTest` `c2` on the Moto), and the Linux build and test run passed ([report](../work/linux-build-office-linux-2026-11-23.json)); still open are the Raspberry Pi Zero W runtime and a WAN-disconnected run (PENDING S-3). once macOS, Linux, Raspberry Pi, and Android all pass protected-link hardware checks, switch `protected_links` to mandatory and delete the unprotected wire path.

The 22 Nov 2026 informal review's other two findings were fixed on 23 Nov: N-2 (an `accept()` error such as too many open files stopped the node; see [protocol resource bounds](protocol.md)) and N-3 (strict restart approval was keyed by contact, not by request; see [forward-secrecy-spec §12](forward-secrecy-spec.md#12-strict-mode-item-6a-node-level-behaviour-and-request-shape-no-ui)). Details: [review report](../work/security-review-2026-11-22.md).

## 11. Group capability proof (E-7 part 2c, step 3; D-31)

A personal Protected Link stays anonymous: only a public relay proves its identity in the handshake. Two nodes that share an eligible group can prove who they are on one link with a *capability*. This is an opt-in message at the application level. It is not part of the handshake and changes no handshake byte.

- **The binding.** Each side of a completed link can read the same 32-byte value: the hash of the handshake (`LinkSession::binding`). It includes both one-time public keys, so it is unique to that connection. It is not secret and does not authenticate anyone.
- **The proof.** The dialling node sends a sealed group-scoped packet of kind capability. Its signature, made with the sender's signing key under the domain `pathweft/group-scoped-link`, covers the version, the group, the sender and recipient node IDs, the kind, the empty body and the binding. The packet is sealed to the recipient's exact encryption key, so only that node can open it. The sender puts a fresh capability ahead of every packet it sends for the group, because nothing on the wire says that a peer refused an earlier one (its gate may have said no for a moment). A repeat costs one small frame.
- **The check.** The receiver first needs an owner route for this exact group and peer (D-32; see below). It then verifies the signature with the exact identity from its own checked group log, for the group named in the packet, and records `(group, peer, key)` on that link. It records nothing for a group or peer that fails the group rules, and it keeps at most one row per group (16 groups at most). A proof replayed on another link, forwarded by the recipient, or signed by a different key fails. A second member who tries to prove a group that another member already proved on the same link is refused (`link_proof_conflict`). The receiver acts on a proof only the first time: a repeat on the same link changes nothing and is not counted or announced again.
- **Lifetime.** The record is in memory, tied to the link, and gone when the link ends. A new link proves again. A capability creates no session and no file. The node also clears the record while the link is still open when the scope ends (the member is removed, blocked, rejected as a replacement, or the group is forgotten). A replacement key of the same member can then prove the group on that link.
- **Use.** A group-scoped packet is accepted only on a link where the same peer has proved the same group. Frames on one link keep their order, so the proof always arrives first. A node proves itself only for an eligible local group and the exact peer it is about to send to.
- **Opt-in to receive (D-32).** A node accepts a proof or any group-scoped packet from a peer only while it holds an owner route (`group route`) for that exact group and peer. Without one the packet is dropped with the reason `no_route`. Clearing the route stops it at once. The node status says `exchange: "no_routes"` while no route exists.
- **Group sessions.** Desktop nodes can use one end-to-end ratchet per group
  and peer. The same link proof is required. Bootstrap and session controls use
  the sealed, signed group packet over the Protected Link. The ratchet protects
  membership events, summaries, receipts and receipt queries once it is ready.
  See [group-scoped sessions](sessions.md#live-group-scoped-sessions).
- **Links with Protected Links off** carry no group-scoped traffic at all.
