# Android Wi-Fi Aware — Direct Wi-Fi Without a Router (E-79, D-70)

**Status:** designed and built on 17 December 2026 (owner decision D-70). Verified by unit/workspace Rust tests, Android JVM tests, Android Lint, and independent code/security review. **Real-phone Wi-Fi Aware check is still pending**, because Android emulators do not have Wi-Fi Aware hardware.

## Why Wi-Fi Aware

Same-router Wi-Fi discovery (E-18) uses UDP multicast on the local Wi-Fi network, which requires both phones to be associated with the same router or hotspot. When users simply have Wi-Fi switched on with no shared router around, same-router multicast sees nothing and traffic falls back to Bluetooth LE.

Wi-Fi Aware (`android.net.wifi.aware`) lets nearby phones discover each other and establish a high-speed IPv6 link-local NAN data path directly over the Wi-Fi radio without joining an access point, without dropping existing router Wi-Fi or internet connectivity, and without requesting Android Location permission.

**References and provenance:** designed strictly from public Android Wi-Fi Aware API manuals and protocol concepts discussed with the owner (acknowledging router-free peer concepts from **Knit** and **BitChat**). Zero code was copied from any third party; all code is Pathweft's own Apache-2.0 implementation.

## Decisions (D-70, 17 December 2026)

1. **Wi-Fi Aware first (Step 1):** build Android Wi-Fi Aware first; Wi-Fi Direct (`E-80`, `D-71`) was subsequently built as the fallback for phones without `FEATURE_WIFI_AWARE` ([Wi-Fi Direct design](android-wifi-direct-design.md)), sharing the 4-link `direct_wifi` budget (`aware:1..4` + `p2p:1..3` <= 4) and giving Wi-Fi Aware priority whenever both phones support it.
2. **Android 13+ (API 33+) only, zero Location permission:** use `ACCESS_WIFI_STATE`, `CHANGE_WIFI_STATE`, and `NEARBY_WIFI_DEVICES` with `android:usesPermissionFlags="neverForLocation"`. Never add `ACCESS_FINE_LOCATION` or `ACCESS_COARSE_LOCATION`. Older Android versions and phones without `FEATURE_WIFI_AWARE` stay cleanly on same-router LAN and Bluetooth.
3. **Policy & privacy controls:** run only while both **"Find paths by itself"** (`discovery`) and **"Protect every link"** (`protected_links`) are enabled (both on by default). Update the privacy policy and Play Console declarations to match.
4. **Path selection & UI:** `LinkKind::DirectWifi` has discovery cost **2**, placing link priority at:
   - same-router Wi-Fi (`lan`, cost 1)
   - Direct Wi-Fi (`direct_wifi`, cost 2)
   - Bluetooth LE (`ble`, cost 4)
   Direct Wi-Fi appears under the **Wi-Fi** group on the Network screen, shows **"Direct Wi-Fi"** on the Person route diagram and Raw Log, and counts as Wi-Fi in Chat traces.

## Architecture

```text
WifiAwareTransport.kt (API 33+ Manager / Publish / Subscribe / NAN Data Path TCP)
        │  Accepted / Dialled TCP socket (link-local IPv6)
        ▼
BleRawPipeBridge.kt (kind = "direct_wifi", role = "initiator" | "responder", slot = "aware:1..4")
        │  Filesystem Unix socket (`adapter.sock`, 0600, AdapterAttach v1 JSON header + raw bytes)
        ▼
pathweft-node (`protected.rs` -> `node.rs`)
        │  Protected Links v1 Noise-like handshake + LinkKind::DirectWifi (cost 2)
        ▼
pathweft-core (`discovery.rs`)
```

- **No cryptographic code in Kotlin:** Wi-Fi Aware establishes only a carrier pipe. Every Pathweft peer identity check, Protected Links handshake, discovery greeting, routing table entry, and end-to-end encrypted envelope stays inside the Rust node and core.
- **Link budget fit:** Android allows at most 4 BLE (`ble:*`), 8 automatic LAN (`lan`), and 4 Direct Wi-Fi (`aware:1`..`aware:4`) discovery links — at most 16 total, fitting inside `MAX_DISCOVERY_LINKS = 16` and `MAX_ADAPTER_LINKS = 16` without raising node caps.
- **Storage & wire compatibility:** `DiscoveryLinkKind::DirectWifi` serialises as `"direct_wifi"`. In `outbox.rs`, persisted `Left` metadata maps `DirectWifi` to `Over::Lan` so outbox file formats stay unchanged. `network_view` answers `"over": "direct_wifi"` in memory.

## Wire Protocol (`WifiAwareProtocol.kt`)

Every message uses Wi-Fi Aware service name `"pathweft"` (protocol version `1`) and carries **no node IDs, public keys, names, or message contents**:

- **Service-Specific Info (`SSI`, 9 bytes)** in unsolicited Publish config:
  - byte `0`: version (`1`)
  - bytes `1..8`: ephemeral 8-byte `localNonce` (fresh CSPRNG value on every `attach`)
- **`SetupReq` (`REQ`, 26 bytes)** sent by Subscriber over discovery L2 message:
  - byte `0`: version (`1`)
  - byte `1`: type (`1`)
  - bytes `2..9`: `initiatorNonce`
  - bytes `10..17`: `expectedResponderNonce`
  - bytes `18..25`: 8-byte random `attemptId`
- **`SetupAck` (`ACK`, 36 bytes)** sent by Publisher over discovery L2 message:
  - byte `0`: version (`1`)
  - byte `1`: type (`2`)
  - bytes `2..9`: `attemptId`
  - bytes `10..17`: `responderNonce`
  - bytes `18..19`: publisher TCP port (`1..65535`, big-endian)
  - bytes `20..35`: 16-char alphanumeric US-ASCII passphrase (`psk`)

### Deterministic tie-breaking

Both phones simultaneously publish (`PUBLISH_TYPE_UNSOLICITED`) and subscribe (`SUBSCRIBE_TYPE_PASSIVE`). Only the device whose unsigned 8-byte `localNonce` is strictly lexicographically smaller (`compareNonces(local, remote) < 0`) sends `REQ` and dials TCP (`role = "initiator"`); the peer accepts TCP (`role = "responder"`). This prevents both devices from dialling at once while keeping identity keys off the discovery plane.

### Connection handshake sequence

1. Publisher detects valid `REQ` -> validates seats/rate in `WifiAwarePolicy` -> opens `ServerSocket(0)` (`soTimeout = 15s`) -> generates fresh 16-char `psk` -> requests NAN Data Path via `ConnectivityManager.requestNetwork(WifiAwareNetworkSpecifier.Builder(publishSession, peerHandle).setPskPassphrase(psk).setPort(port).setTransportProtocol(6).build())` **before** replying -> sends `ACK`.
2. Subscriber validates `ACK` -> requests NAN Data Path with `WifiAwareNetworkSpecifier.Builder(subscribeSession, peerHandle).setPskPassphrase(psk).build()`.
3. On `onCapabilitiesChanged`, Subscriber extracts `WifiAwareNetworkInfo.peerIpv6Addr`, guards with an `AtomicBoolean`, and dials `peerIpv6Addr:port` via `network.socketFactory` with a 10 s connect timeout.
4. Publisher accepts sockets in a loop within the 15 s deadline (immediately rejecting non-IPv6/non-link-local callers without waiting), checks each accepted socket's remote address and scope against `WifiAwareNetworkInfo.peerIpv6Addr` and its resolved local `NetworkInterface` name against `LinkProperties.interfaceName`, immediately closes `ServerSocket` on match, and starts `BleRawPipeBridge` with `kind = "direct_wifi"`.

## Bounds & Deduplication (`WifiAwarePolicy.kt`)

- **Seats:** `maxLinks = hwMaxDataPaths.coerceIn(1, 4)`, split into at most `min(2, maxLinks)` accepted links and `min(2, maxLinks)` dialled links (never > 4 total links or > 4 slots `"aware:1".."aware:4"`).
- **Pending bounds:** at most 2 pending inbound and 2 pending outbound setups; every pending setup expires after 20 s (`sweepExpired` retains swept attempt IDs until drained, and the transport's 5 s `runSweep` also sweeps by local timestamp and handles `onMessageSendFailed` so expired sockets and `NetworkCallback`s never leak).
- **Rate limit & cooldown:** at most 8 inbound `REQ`s accepted per 60 s sliding window (cap checks happen before updating the peer table, so rejected floods never evict honest peers' cooldown state); failed setups apply exponential cooldown per peer (`15 s -> 30 s -> 60 s`), reset after a healthy link >= 30 s.
- **Peer table & redial cache:** policy cooldown state is bounded to 64 tracked nonces, evicting the oldest idle peer. Transport keeps a bounded discovered-peer cache (`<= 64`, pruned on `onServiceLost` API 31+, after 5 consecutive failed dials, or after 10 min idle) so `runSweep` redials eligible smaller-nonce peers cleanly after cooldown or lifted `also_on` suppression even when Android does not re-fire `onServiceDiscovered`.
- **Deduplication (`also_on` + link-kind scoping):**
  - Inside `WifiAwareTransport`: at most one active or pending link per remote `nonceHex`.
  - Inside Rust `pathweft-core`: twin detection (`same_ends` / `on_twins`) is scoped by `LinkKind`, so redundant `DirectWifi` links to the same neighbour collapse to one, redundant `Ble` links collapse to one, while `Lan`, `DirectWifi`, and `Ble` links to the same neighbour coexist so the node automatically picks the lowest-cost path (`1 < 2 < 4`) and falls back immediately when a higher-priority link drops.
  - When a dialled Direct Wi-Fi link closes and `BleRawPipeBridge` learns `also_on = "aware:N"` from `adapter.sock`, `WifiAwarePolicy` suppresses redialling that peer until slot `aware:N` closes (up to a 300 s failsafe).

## Security & Privacy Notes

- **Two-arg `attach`:** uses `WifiAwareManager.attach(callback, handler)` and never registers `IdentityChangedListener`, avoiding extra MAC/location identity exposure.
- **Passphrase scope vs real encryption:** because the temporary `psk` and port travel in cleartext discovery follow-up messages (`ACK`), the passphrase serves to satisfy Android 13+'s `WifiAwareNetworkSpecifier` API requirement and stop accidental crosstalk — it does **not** authenticate or protect against an active nearby sniffer. **Protected Links v1** + Pathweft's end-to-end envelope encryption provide the real confidentiality, integrity, and peer authentication.
- **Strict socket hygiene:** `ServerSocket` closes as soon as the matching NAN peer is accepted; accepted TCP connections are verified against the NAN peer's exact `WifiAwareNetworkInfo.peerIpv6Addr` (link-local IPv6 bytes + scope ID) and resolved local `NetworkInterface` name against `LinkProperties.interfaceName` within the 15 s window; no blocking I/O or binder calls execute inside state locks, and non-forced enable sync skips duplicate binder calls when already active/unavailable/unpermitted/backed off (`15 s -> 30 s -> 60 s` until discovery actually starts).
- **Discovery visibility:** any Android 13+ Wi-Fi Aware scanner nearby can see service `"pathweft"` and an 8-byte random session nonce that remains constant for the duration of the Wi-Fi Aware attach session (rotating only when Wi-Fi Aware restarts). Just as with Pathweft's Bluetooth service advertisement, a nearby scanner can recognise the same phone across NAN MAC rotations while Wi-Fi Aware stays attached, while learning no name, node ID, or public key. Follow-up `REQ`/`ACK` frames carry only session nonces, an attempt ID, the local port, and the temporary passphrase. Disabling **"Find paths by itself"** or stopping Pathweft stops Wi-Fi Aware discovery immediately.

## Known Limits

- Requires Android 13 (API 33+) and device hardware supporting `FEATURE_WIFI_AWARE` (with device Wi-Fi switched on). Android emulators lack Wi-Fi Aware hardware and cannot establish NAN data paths in automated emulator tests.
- Phones whose `WifiAwareManager.characteristics?.numberOfSupportedDataPaths` is `1` can hold one active Direct Wi-Fi link (accepted or dialled) at a time.
- **Nearby `REQ` or stray-accept DoS (accepted):** anyone who can hear the SSI broadcast can send crafted `REQ` frames with a small initiator nonce (e.g. all-zero); sending ~6–8 valid-shaped `REQ`s per minute can keep both pending inbound seats busy for other strangers, and flooding stray connects against the temporary ACK port during the 15 s accept window can tie up or delay an inbound accept. Honest contacts still connect over Bluetooth or same-router LAN.

## Real-Phone Verification Checklist

Use two or three Android 13+ phones that report `FEATURE_WIFI_AWARE` with **Wi-Fi switched ON** and **disconnected from every router and hotspot** (mobile data off or ignored):

1. Start Pathweft on both phones; confirm **NEARBY_WIFI_DEVICES** (`Nearby devices`) is granted with **zero Location permission** prompt and zero Location grant in Android App Info.
2. Confirm the Network screen **Wi-Fi** section transitions to `"Looking for Direct Wi-Fi devices nearby"` and then `"1 Direct Wi-Fi device nearby"`.
3. Open a contact's Person page and verify the route shows **`Direct Wi-Fi`**; exchange messages both ways and check delivery receipts and Chat trace (`"First sent ... over Wi-Fi, direct"`).
4. With 3 phones (e.g., all 3 in range or A–B–C), confirm messaging and multi-hop relay over Direct Wi-Fi, then join a shared router Wi-Fi and confirm traffic switches to `lan` (cost 1), then leave the router and confirm `direct_wifi` (cost 2) continues, then turn off Wi-Fi on one phone and confirm Bluetooth (`ble`, cost 4) carries traffic seamlessly.
5. Reconnect test (M3): walk one phone out of Wi-Fi Aware range until the link drops, then bring it back in range (and separately test after a transient setup failure) and confirm Direct Wi-Fi reconnects cleanly without toggling Pathweft off and on.
6. Toggle **"Find paths by itself"** off and confirm Wi-Fi Aware stops (`WifiAwareTransport` status `active: false`).
