# Android Wi-Fi Direct — Direct Wi-Fi for Phones Without Wi-Fi Aware (E-80, D-71)

**Status:** designed and built on 17 December 2026 (owner decision D-71), shipped in `0.3.5` (code `8`), and extended for `0.3.6` (code `9`) after real-phone `0.3.5` testing (18 December 2026, Pixel 9a ↔ Moto g52) showed that Pixel 9a's Wi-Fi HAL limits secondary interfaces (`[P2P, NAN, AP]`) to `maxIfaces=1` and kept `WifiP2pService` in `P2pDisabledState` while Pathweft held `aware_nmi0` open. Checked by Android JVM tests and Lint; real-phone verification of the Aware ↔ Direct radio handoff is pending.

## Why Wi-Fi Direct

[E-79](android-wifi-aware-design.md) links phones without a router over Wi-Fi Aware. On 17 December 2026 the owner's two phones showed the gap (the internal work log, 16:55 UTC entry):

- The **Moto g52** (LineageOS, Android 17) has `android.hardware.wifi.direct` but **no** `android.hardware.wifi.aware`, so Direct Wi-Fi never started on it. The **Pixel 9a** has both.
- Both phones were on the same 2.4 GHz router, which kept wireless clients apart (client isolation): same-router Wi-Fi (E-18) could not link them, and the app gave no hint why.

Wi-Fi Direct (`android.net.wifi.p2p`) is on nearly every Android phone. One phone becomes a *group owner*, a small access point of its own; the others join it as *clients*. Phones keep their normal Wi-Fi connection while they do this. Owner: "build wifi direct and the clearer wifi messages".

**Provenance:** designed from the public Android `WifiP2pManager`, `WifiP2pConfig.Builder` and Wi-Fi P2P DNS-SD documentation and Pathweft's own E-18/E-79 code. No third-party code.

## Decisions (D-71, 17 December 2026)

1. **Fallback after Wi-Fi Aware.** Wi-Fi Direct carries Direct Wi-Fi only where Wi-Fi Aware cannot: two phones that both use Wi-Fi Aware never pair over Wi-Fi Direct, and a phone that has a Wi-Fi Aware link opens no Wi-Fi Direct window (most chips cannot run both, and Android would end the Aware link). Phones with both, like the Pixel 9a, still look for Wi-Fi Direct devices when they have no Aware link, so the Pixel can reach the Moto.
2. **Same rules as E-79.** Android 13+ (API 33+) only; `NEARBY_WIFI_DEVICES` with `neverForLocation`; the app never asks for Location. Runs only while the node runs with **Find paths by itself** (`discovery`) and **Protect every link** (`protected_links`) on (`NodeSwitches.wifiDirectEnabled`), which is always so since 0.3.26 (D-129). Phones below Android 13 or without `FEATURE_WIFI_DIRECT` do nothing.
3. **Same link as E-79.** A Wi-Fi Direct link is a TCP socket piped into the node's `adapter.sock` by `BleRawPipeBridge` with kind `direct_wifi` (cost 2, shown as **Direct Wi-Fi**). No Rust change for the link itself. Protected Links v1 authenticates and encrypts; the Wi-Fi Direct passphrase is not a security boundary.
4. **Clearer Wi-Fi row** on the Network screen: it names the mechanism (Wi-Fi Aware, Wi-Fi Direct, both, or "Direct Wi-Fi isn't available on this phone"), the states (looking, N devices, needs permission with **Allow**, Android too old) and a router hint when Pathweft devices are heard on this Wi-Fi but links to them fail. The hint needs one new node status field, `discovery.lan.unreachable` (below).

## Architecture

```text
WifiDirectTransport.kt (API 33+: WifiP2pManager channel, DNS-SD ads, group owner / client, TCP)
        │  TCP socket on the Wi-Fi Direct group (owner accepts, client dials) + 21-byte preamble
        ▼
BleRawPipeBridge.kt (kind = "direct_wifi", role = "responder" (owner) | "initiator" (client), slot = "p2p:1..3")
        │  adapter.sock (0600, AdapterAttach v1 JSON header + raw bytes)
        ▼
pathweft-node → Protected Links v1 → LinkKind::DirectWifi (cost 2) → pathweft-core discovery
```

- `WifiDirectProtocol.kt`: the advertisement (TXT record) codec, the group credentials and the preamble. Pure Kotlin.
- `WifiDirectPolicy.kt`: who hosts and who joins, the peer table, cooldowns, places, rate limits and the window backoff. Pure Kotlin, with an injectable clock.
- `WifiDirectTransport.kt`: the Android side. Everything that changes state runs on one handler thread (`pathweft-wifi-direct`); only `status()` reads a copy under a lock. No binder call and no blocking I/O runs inside a lock (the E-79 lesson). Sockets accept, read and dial on their own short-lived daemon threads and post their results back.
- `WifiDirectPermissions.kt`: API level, feature and permission rules shared by the start flow and the screen.

## How phones find each other

Wi-Fi Direct finds nearby phones with Wi-Fi P2P service discovery (DNS-SD over Wi-Fi Direct). Every phone advertises one local service, instance `pathweft`, type `_pathweft._tcp`, and asks for exactly that record (`WifiP2pDnsSdServiceRequest.newInstance("pathweft", "_pathweft._tcp")`, a TXT query). The answer is read from the TXT record only; the sender's device address is never used (Android may hide it without Location anyway).

### The advertisement (TXT record, protocol version 1)

| Key | Value |
|---|---|
| `v` | `1` |
| `n` | session nonce: 16 lowercase hex (8 random bytes), new for every window; kept while this phone owns or is in a group |
| `r` | `i` looking, `g` group owner with a free place, `f` group owner without a free place |
| `a` | `1` when this phone uses Wi-Fi Aware for Direct Wi-Fi (supported, switched on, permitted), else `0` |
| `l` | `1` while this phone has a working same-router Wi-Fi link (`discovery.lan.links` > 0), else `0` |
| `s` | the network name this phone uses when it owns a group: `DIRECT-` + 2 random letters or digits + `-` + 10 random letters or digits (20 bytes; Android requires the `DIRECT-xy` start), new for every window |
| `k` | the passphrase of that group: 16 random letters or digits |
| `p` | the TCP port of the owner's listener on the group, random in 49152–65535 |
| `h` | only while hosting: up to 3 comma-separated 8-hex prefixes of the nonces of the looking phones it is about to host |

Every phone advertises its would-be group credentials from the start, so a joining phone never needs a second discovery round after the owner's discovery stops. A record with another version, a missing key, a malformed value or this phone's own nonce is ignored. No name, node ID, key, contact or counter is in it.

### Who hosts, who joins

Each phone keeps a table of the advertisements it heard in this window (at most 64, keyed by nonce, used for 20 s after the last hearing). A peer is **eligible** when it is not this phone, not cooling down, not suppressed (below), and the pair is not skipped: **both `a=1`** (they meet over Wi-Fi Aware) or **both `l=1`** (they very likely share a working router). Then, every second during a window:

1. **Join** the eligible peer with the largest nonce that is either a group owner with a free place (`r=g`) or a looking phone with a larger nonce that lists this phone in `h`.
2. Otherwise **host**, once the window has been open for 4 s, when there is at least one eligible looking phone with a smaller nonce, no eligible looking phone with a larger nonce (a larger one that was heard for 15 s and still does not list this phone no longer counts), and no group owner with a free place. The phone lists up to 3 of the smaller ones (most recently heard first) in `h`, keeps advertising for 8 s so they can read it (clients wait 4 s after seeing their prefix before joining), then creates its group.
3. Otherwise wait.

The largest nonce of a group of phones that hear each other hosts, the others join it, and nonces are new in every window, so a pair that missed each other once is ordered differently next time.

### The group

- **Owner:** `createGroup` with `WifiP2pConfig.Builder().setNetworkName(s).setPassphrase(k).enablePersistentMode(false)` and the band left to Android (API 29+); up to 20 s for the group to form. It then binds a TCP listener to its group address (the IPv4 address of the group's interface from `requestGroupInfo`, normally 192.168.49.1) and port `p`, and advertises `r=g` with the same credentials. It accepts only callers from the group's subnet, reads the preamble within 5 s, and checks that the owner nonce in it is its own and the client nonce is new. At most 3 clients (and never more Direct Wi-Fi links than 4 minus the Wi-Fi Aware links), at most 2 preambles read at once, at most 8 accepted connections a minute. Each client gets slot `p2p:1`..`p2p:3`, role `responder`. The owner removes its group when no link came within 60 s, 30 s after its last link closed, on errors, and on stop.
- **Client:** `connect` with `WifiP2pConfig.Builder().setNetworkName(s).setPassphrase(k)` and no device address: Android (10+) scans for the network name and joins without asking the user on either phone (OEM builds may still show a notice). Policy ticks enforce a ~60 s join timeout across group formation, polling `WifiP2pInfo.groupOwnerAddress` (up to 10 attempts at ~1 s intervals), and TCP dial attempts to port `p` (up to 3 tries, each sleep and `connect` timeout clamped to one shared 20 s dial deadline, with teardown closing any in-flight dial socket), a check that the socket's local address is on the group's interface, the preamble, then slot `p2p:1`, role `initiator`. The client leaves the group when its link ends.
- **Preamble** (client → owner, first 21 bytes): `PWDW`, version `1`, the client's nonce (8 bytes), the owner's nonce (8 bytes). Then the bytes of Protected Links flow unchanged.
- A group is **ours** only when Android's group has our network name. Pathweft never removes, cancels or joins over a group it did not create (another app such as Android Auto, or the system), and opens no window while such a group exists.

## Windows and power

Wi-Fi Direct discovery runs only in **windows of 30 s**: at the same wall-clock times on every phone (every 5 minutes, aligned to the clock, as E-18 does every 3 minutes), when Direct Wi-Fi starts, when the phone is unlocked, and when the Network screen opens (at most once a minute). Between windows Pathweft holds no Wi-Fi Direct channel at all, so Android can switch the P2P interface off. A hosting or joining that has started finishes past the end of its window, bounded by its timeouts. A window that is due while the phone sleeps waits for the phone to wake (no alarm wakes it).

During a window: the advertisement is published, the TXT query is added, and `discoverServices` is repeated every 5 s while looking. At the end of a window without a group: `stopPeerDiscovery`, `clearServiceRequests`, `clearLocalServices`, and the channel is closed.

**Backoff.** After a hosting or joining that ended without a link, the next 0, 1, 2, 4, then at most 5 scheduled windows are skipped; a link resets it. Windows the owner causes (start, unlock, Network screen) are never skipped. Inside a window a peer that failed waits 15 s, then 30 s, then 60 s (reset after a link that lasted 30 s).

## Bounds, budget and deduplication

- **Places:** both transports share one atomic reservation budget (`DirectWifiBudget`: max 4 total seats across `WifiAwareTransport` including pending setups and `WifiDirectTransport`, max 3 Wi-Fi Direct clients; owner ≤ 3 clients, client ≤ 1 group), so Direct Wi-Fi never exceeds 4 places in the node's discovery budget (4 Bluetooth + 8 LAN + 4 Direct Wi-Fi = 16 discovery links).
- **Peer table:** 64 entries per window, oldest idle evicted. Ads older than 20 s are not used.
- **Twins:** the node deduplicates links per kind. A Wi-Fi Aware link and a Wi-Fi Direct link to the same neighbour are both `direct_wifi`, so the node closes one; a client whose link closed learns `also_on` from the node and does not join that owner again while the other slot lasts (at most 300 s). The `a` rule makes such twins rare.
- **Same router:** the node does not compare `lan` with `direct_wifi` links (twins are per kind, and phones' links are anonymous), so it cannot tell a pair that is already linked over the router. The `l` rule stands in for that: two phones that both have a working same-router link do not pair over Wi-Fi Direct. The price: two phones that each have a working router link on **different** routers do not pair over Wi-Fi Direct either (they still meet over Bluetooth). A Rust change to compare link kinds was rejected as too invasive for this step.

## The router hint (`discovery.lan.unreachable`)

The node already gives up on a same-router neighbour whose dial (TCP or Protected Links handshake) failed and that never answered within 30 s, and keeps its address in a 5-minute cooldown (E-18). It now also remembers such addresses while they keep announcing, and `status` reports their number as `discovery.lan.unreachable`:

- an address counts after its link was given up that way, and stops counting when it has not been heard for 65 s, when it says it leaves, when a later link to it answers, or when the network changes (the count is per network);
- at most 256 addresses are remembered; no address is ever reported.

The Wi-Fi row shows the hint only when the node announces on this Wi-Fi, has no working same-router link, and `unreachable` > 0. A failed dial has other causes too (a firewall, a phone that left without a word), so the text says "may". If the router also drops the multicast announcements between its clients, the phones never hear each other and the hint cannot appear: on the owner's 2.4 GHz router the phones' announcements reached the workstation on 5 GHz, but whether they reached each other was not checked.

## The Wi-Fi row

The row is a list of lines; TalkBack reads the title and the lines as one item, the lines joined with ". ".

| State | Line |
|---|---|
| Network off | Off |
| Same-router links | N Pathweft device(s) on this Wi-Fi |
| Heard but unreachable, no link | Pathweft devices are on this Wi-Fi, but the router may not let them connect |
| Announcing | Looking for Pathweft devices on this Wi-Fi |
| Wi-Fi connected / not connected | Connected / Not connected (only when no other line says more) |
| Permission missing | Direct Wi-Fi needs permission for Nearby devices. (**Allow**) |
| Direct Wi-Fi links | N Direct Wi-Fi device(s) nearby, over Wi-Fi Aware / over Wi-Fi Direct / over Wi-Fi Aware and Wi-Fi Direct |
| Looking | Looking for Direct Wi-Fi devices nearby, using Wi-Fi Aware / using Wi-Fi Direct / using Wi-Fi Aware and Wi-Fi Direct |
| Android 12 or older | Direct Wi-Fi needs Android 13 or later. |
| Neither feature | Direct Wi-Fi isn't available on this phone. |

## Security and privacy

- **Not a security boundary:** the passphrase travels in clear in the advertisement, so anyone nearby who runs Wi-Fi Direct service discovery can join a Pathweft group. Joining gives a stranger what a stranger on a shared router gets: a place in the group (a nuisance, bounded by the limits above) and an anonymous Protected Link to the owner's node, which carries only discovery traffic. Protected Links v1 and the end-to-end envelope give confidentiality, integrity and peer authentication.
- **What a nearby Wi-Fi Direct scanner sees:** that a Pathweft phone is near, the window nonce (new every window), the two flags, and the would-be group credentials. Also Android's own **Wi-Fi Direct device name** of the phone, which Android puts in its discovery answers and, while it owns a group, in the group's beacons: usually the phone's model or the name the owner gave the phone, sometimes `Android_` and four characters. Pathweft cannot change it (no public API). It is what any phone nearby already sees when its owner opens Wi-Fi Direct in Android's settings; the windows limit how often it is visible. Android 10 and later may randomise the Wi-Fi Direct device address (it depends on the phone).
- **Wi-Fi scanners** (a laptop's Wi-Fi list) see the group's random `DIRECT-xy-…` network name while it exists.
- **Socket hygiene:** the owner's listener is bound to the group address only, accepts the group's subnet only, closes callers that send no valid preamble within 5 s, and closes with the group. The client checks that its socket runs on the group's interface, so a router whose own subnet is 192.168.49.0/24 cannot take the connection.

## Concurrency with normal Wi-Fi and other apps

- **Normal Wi-Fi stays connected.** Android runs Wi-Fi Direct alongside the router connection. On single-radio chips the group shares the router's channel (or time-shares), so Wi-Fi throughput may dip while a group exists.
- **Wi-Fi Aware:** most phones cannot run Wi-Fi Aware and Wi-Fi Direct at the same time (Pixel 9a's HAL allows only `maxIfaces=1` across `[NAN, P2P, AP]` alongside `wlan0`, and Moto g52's HAL likewise disallows simultaneous `STA + NAN + P2P`), and Android does not auto-evict Pathweft's own `aware_nmi0` interface when Pathweft tries to open P2P. Therefore, before opening a Wi-Fi Direct window when Wi-Fi Aware has 0 active or pending links, Pathweft serializes an explicit Wi-Fi Aware pause through Aware's handler thread (fencing out any in-flight `attach()` and closing `aware_nmi0` while keeping `a=1` in Wi-Fi Direct ads so two Aware phones still skip pairing over P2P), waits 600 ms after pause acknowledgement for the HAL interface to settle before starting Wi-Fi Direct discovery, and resumes Wi-Fi Aware automatically (with generation-bound attach retry backoff if `p2p0` takes longer to tear down) once Wi-Fi Direct returns to idle. Group probes and post-channel-loss cleanup use bounded deadlines so failed cleanup never leaves Wi-Fi Aware paused. Phones with an active or pending Wi-Fi Aware link still open no Wi-Fi Direct window.
- **Other apps:** Pathweft opens no window while another app's group exists and never removes it. `stopPeerDiscovery` at the end of a window is device-wide in Android, so it can end another app's peer search early.
- Wi-Fi Direct needs Wi-Fi switched on, not connected.

## Known limits

- **Aware/Direct handoff and P2P pairing not yet end-to-end verified on real phones.** On `0.3.5`, Moto g52 ran P2P discovery scans cleanly and both phones showed the router isolation hint, while Pixel 9a stayed in `P2pDisabledState` because `aware_nmi0` held the chip's single secondary slot; the Aware-pause handoff and end-to-end Pixel ↔ Moto P2P pairing remain to be verified live. Service discovery between Android phones is also known to be slow or flaky on some builds, and whether a group owner still answers service discovery after its group formed differs between chips (the design does not need it for the first pairing, only for late joiners).
- The virtual phones (Android emulator 37.3) were not used: Google's notes say Wi-Fi Direct works between emulators since emulator 36.5, but service discovery and group credentials there are undocumented, and E-18 found that the virtual phones do not share a network. Only JVM tests, Lint and a build checked this code.
- The first link can take up to one window period (5 minutes) unless both owners open the Network screen at about the same time.
- A phone with a Wi-Fi Aware link does not look for Wi-Fi Direct devices, so a Wi-Fi Direct-only phone cannot join two Pixels that are linked over Wi-Fi Aware; it reaches them over Bluetooth.
- The `l` rule (above) can stop two phones on different working routers from pairing.
- The Person page and Chat show **Direct Wi-Fi** for both mechanisms: the node's path does not say which one carries it.
- Nearby "join and occupy" (accepted): a stranger who reads the advertisement can join a group and take client places, or flood the owner's port; honest phones still meet over Bluetooth or same-router Wi-Fi.

## Real-phone checklist (Moto g52 ↔ Pixel 9a)

Both phones on a build with E-80, Android 13+, Wi-Fi **on**. Either the router switched off (or both phones disconnected from every router, Wi-Fi still on), or both on the isolating 2.4 GHz router.

1. Start Pathweft on both. The Moto now asks for **Nearby devices** at start (it never did, having no Wi-Fi Aware); allow it. App info must show no Location permission.
2. Network screen, Wi-Fi row: the Moto says "Looking for Direct Wi-Fi devices nearby, using Wi-Fi Direct"; the Pixel "… using Wi-Fi Aware and Wi-Fi Direct" (during a Wi-Fi Direct window the Pixel may briefly show only "using Wi-Fi Direct", if Android stops Wi-Fi Aware for it).
3. Open the Network screen on both phones within a few seconds (each opening starts a window), or wait up to 5 minutes for the shared window.
4. Within about 30 s of a shared window both rows say "1 Direct Wi-Fi device nearby, over Wi-Fi Direct". The Person page shows the route **Direct Wi-Fi**; send messages both ways and check receipts.
5. Read-only checks: `adb shell dumpsys wifip2p` on the owner shows a group named `DIRECT-xy-…` with one client; `adb logcat` shows no crash.
6. Router hint: with both phones on the isolating router and the router on, after about a minute line 1 says "Pathweft devices are on this Wi-Fi, but the router may not let them connect" **if** the phones hear each other's announcements; otherwise it stays "Looking for Pathweft devices on this Wi-Fi" (the router drops the announcements too).
7. Walk one phone away until the link drops; the client leaves the group and the owner removes it within about a minute (`dumpsys wifip2p`). Come back: the link forms again in a later window.
8. Switch Pathweft off on one phone: its group or window ends at once and no `DIRECT-` group remains.
9. With a second Wi-Fi Aware phone: the two Wi-Fi Aware phones link over Wi-Fi Aware and never form a Wi-Fi Direct group with each other.
