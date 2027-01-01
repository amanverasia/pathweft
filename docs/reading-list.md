# Peer-to-peer reading list

This list is for anyone new to peer-to-peer networking who wants to understand or work on Pathweft.

**Do not read this page top to bottom.** It is a curated shelf, not a course to finish in one sitting. Pick one of the two starting tracks below, then pull from Sections 1 to 8 only when you are designing, debugging or curious about that part of Pathweft.

Times are rough estimates. Links were checked on 14 December 2026; additions and updates were checked on 1 January 2027.

## How to use this list

1. **Start with short, visual explainers and a live demo** before opening any academic paper or formal spec.
2. **Keep Pathweft open beside what you read.** Every section links straight to the matching Pathweft docs and source files.
3. **Skim long papers in two passes.** Read only the abstract, introduction, diagrams and conclusion first (10 to 15 minutes). Read the middle only when a specific mechanism answers a question you actually have.
4. **Use the level tags** in each table:
   - `Intro` — plain-language overview or short video; start here.
   - `Core` — directly explains how Pathweft is built.
   - `Deep dive` — formal specification or academic paper for when you want the full details.

**Quick jump:**
[How Pathweft fits together](#how-pathweft-fits-together) ·
[Fast start (3–4 h)](#fast-start-3-to-4-hours-no-papers) ·
[First week (10–12 h)](#first-week-10-to-12-hours-with-code) ·
[1. Fundamentals](#1-fundamentals-what-peer-to-peer-means) ·
[2. Routing & mesh](#2-multi-hop-routing-and-mesh-networks) ·
[3. Store-and-forward](#3-store-and-forward-and-delay-tolerant-delivery) ·
[4. Encryption & ratchets](#4-encryption-identity-and-forward-secrecy) ·
[5. Open-network security](#5-security-of-open-networks) ·
[6. Local radios & platform](#6-local-radios-and-platform-code) ·
[7. Internet & NAT](#7-internet-paths-and-nat-traversal) ·
[8. DHTs & gossip (contrast)](#8-vocabulary-and-contrast-dhts-and-gossip) ·
[Exercises](#hands-on-exercises)

## How Pathweft fits together

Read the [README](../README.md) and [Protocol overview](protocol.md) first, then keep these paths open while you read:

| Part | Code | Plain-language doc / spec | What it does |
|---|---|---|---|
| Message crypto | [`crypto.rs`](../crates/pathweft-core/src/crypto.rs) | [Protocol overview](protocol.md) | libsodium `crypto_box` envelopes between pinned contacts, and sealed boxes for anonymous sends |
| Identity & contacts | [`contact.rs`](../crates/pathweft-core/src/contact.rs) | [Contacts](contacts.md) · [Identity v2](identity-v2-spec.md) | Two-key identities, QR contact cards and 30-digit verification codes |
| Link encryption | [`link.rs`](../crates/pathweft-core/src/link.rs) | [Protected Links v1](protected-links-spec.md) | Scrambles every hop-to-hop radio and LAN connection with fresh temporary keys |
| Forward secrecy | [`ratchet.rs`](../crates/pathweft-core/src/ratchet.rs) | [Sessions guide](sessions.md) · [Spec](forward-secrecy-spec.md) | Signal-style Double Ratchet sessions so each message uses its own key and old keys are deleted |
| Forwarding | [`router.rs`](../crates/pathweft-core/src/router.rs) | [Protocol overview](protocol.md) | Hop limits, duplicate suppression and next-hop routes |
| Route discovery | [`discovery.rs`](../crates/pathweft-core/src/discovery.rs) | [Discovery](discovery.md) · [Spec](discovery-spec.md) | A clock-free state machine: hellos, route requests, link costs, rate limits and sealed hops |
| Private groups | [`group/`](../crates/pathweft-core/src/group/) | [Groups](groups.md) · [Messages spec](group-messages-spec.md) | Signed membership logs, invitations, live delivery and missed-message catch-up |
| Nearby public notes | [`nearby.rs`](../crates/pathweft-core/src/nearby.rs) · [`spread.rs`](../crates/pathweft-core/src/spread.rs) | — | Short local notes over Bluetooth and local Wi-Fi (never over the internet) |
| Internet relays | [`internet/`](../crates/pathweft-core/src/internet/) | [Internet over Nostr](internet-nostr-spec.md) | Optional internet path carrying Pathweft envelopes over public Nostr relays (NIP-44 v2 / NIP-59) |
| Node service | [`pathweft-node/`](../crates/pathweft-node/) | [Outbox](outbox.md) · [Inbox](inbox.md) · [Mailbox spec](relay-mailbox-spec.md) | TCP and LAN links, outbox, inbox, receipts, offline relay mailbox and app interface |
| Bluetooth LE (desktop) | [`pathweft-ble/`](../crates/pathweft-ble/) | — | Carries node frames over an LE L2CAP channel on Linux and macOS |
| Android app & radios | [`android/`](../android/) · [`pathweft-android/`](../crates/pathweft-android/) | [Getting started](getting-started.md) · [Wi-Fi Aware](android-wifi-aware-design.md) · [Wi-Fi Direct](android-wifi-direct-design.md) | The same Rust node behind a JNI bridge, plus Android BLE, Wi-Fi Aware and Wi-Fi Direct transports |
| Encrypted photo store & direct tests | [`pathweft-store/`](../crates/pathweft-store/) · [`pathweft-iroh-trial/`](../crates/pathweft-iroh-trial/) | — | Temporary encrypted photo drop-off over the internet, and opt-out direct-connection (iroh) trials |

Pathweft does **not** use a distributed hash table (DHT), gossipsub or the Noise framework today. Those stay in [Section 8](#8-vocabulary-and-contrast-dhts-and-gossip) because they are standard vocabulary in the field, and comparing them with Pathweft's choices is the fastest way to see why Pathweft is built the way it is.

## Fast start (3 to 4 hours, no papers)

If you are new to networking and want the big picture before touching any code or academic papers, do just these six items in order:

1. **Watch:** [This App Works Without Internet? (Jack Dorsey's BitChat)](https://www.youtube.com/watch?v=hdRn3DQ_C_Y), Better Stack (4 min) — quick visual intro to phone-to-phone Bluetooth messaging.
2. **Read:** [What is libp2p](https://docs.libp2p.io/concepts/introduction/overview/) ([GitHub mirror](https://github.com/libp2p/docs/blob/master/content/concepts/introduction/overview.md)) (15 min) — why peer-to-peer differs from client-server and what problems every P2P system has to solve.
3. **Read & run:** Pathweft's [README](../README.md) and [Protocol overview](protocol.md) (30 min), then run `python3 scripts/demo.py` and `python3 scripts/discovery_demo.py` so you see three real nodes relaying encrypted text in your terminal.
4. **Read:** [Meshtastic mesh broadcast algorithm](https://meshtastic.org/docs/overview/mesh-algo/) (20 min) and [Briar: how it works](https://briarproject.org/how-it-works/) (15 min) — two clear, real-world designs for multi-hop meshes and offline mailboxes.
5. **Read:** Pathweft's [Sessions guide](sessions.md) (15 min) and Signal's [Safety number updates](https://signal.org/blog/safety-number-updates/) (10 min) — how forward secrecy and in-person key checks work in plain terms.
6. **Watch:** [What is Meshtastic?](https://app.media.ccc.de/v/what-is-meshtastic), CCC (35 min) and read [How NAT traversal works](https://tailscale.com/blog/how-nat-traversal-works) (1 h, skim the diagrams first) — why local radios matter and why direct internet connections between phones are hard.

## First week (10 to 12 hours, with code)

For someone ramping up to contribute to Pathweft. Each day moves from concrete intuition to the matching code and one deeper reading:

1. **Day 1 — Big picture & live demos (2.5 h):**
   - Watch [Better Stack on BitChat](https://www.youtube.com/watch?v=hdRn3DQ_C_Y) (4 min) and read [What is libp2p](https://docs.libp2p.io/concepts/introduction/overview/) ([GitHub mirror](https://github.com/libp2p/docs/blob/master/content/concepts/introduction/overview.md)) (15 min).
   - Read Pathweft's [README](../README.md) and [Protocol overview](protocol.md) (30 min), then run `python3 scripts/demo.py` and `python3 scripts/discovery_demo.py`.
   - Read the [bitchat whitepaper](https://github.com/permissionlesstech/bitchat/blob/main/WHITEPAPER.md) (1.5 h) — the closest public design to Pathweft (phones relaying encrypted messages over BLE with hop limits, store-and-forward and pinned identities).
2. **Day 2 — Multi-hop routing (2.5 to 3 h):**
   - Read [Meshtastic mesh broadcast algorithm](https://meshtastic.org/docs/overview/mesh-algo/) (20 min), [Briar: how it works](https://briarproject.org/how-it-works/) (15 min), and [Network protocols, sans I/O](https://sans-io.readthedocs.io/) (20 min, explains why `discovery.rs` never touches clocks or sockets).
   - Read [AODV, RFC 3561](https://www.rfc-editor.org/rfc/rfc3561), sections 1 to 6 only (2 h), alongside Pathweft's [Discovery](discovery.md) and [`discovery.rs`](../crates/pathweft-core/src/discovery.rs).
3. **Day 3 — Store-and-forward & internet fallback (2 h):**
   - Read Pathweft's [Relays and storage](relays-and-storage.md) and [Relay mailbox spec](relay-mailbox-spec.md) (45 min), then run `python3 scripts/mailbox_demo.py --discovered`.
   - Skim [Delay-Tolerant Networking Architecture, RFC 4838](https://www.rfc-editor.org/rfc/rfc4838), sections 1 to 3 (30 min), and read [bitchat whitepaper, section 6](https://github.com/permissionlesstech/bitchat/blob/main/WHITEPAPER.md#6-store-and-forward) (25 min).
   - Read Pathweft's [Internet over Nostr spec](internet-nostr-spec.md) (20 min) to see how Pathweft uses public relays when peers are far apart.
4. **Day 4 — Encryption, identity & forward secrecy (2 h):**
   - Read libsodium [authenticated encryption](https://libsodium.gitbook.io/doc/public-key_cryptography/authenticated_encryption) (20 min), [sealed boxes](https://libsodium.gitbook.io/doc/public-key_cryptography/sealed_boxes) (15 min), and Signal's [Safety number updates](https://signal.org/blog/safety-number-updates/) (10 min), then read [`crypto.rs`](../crates/pathweft-core/src/crypto.rs) and [`contact.rs`](../crates/pathweft-core/src/contact.rs).
   - Read Pathweft's [Sessions guide](sessions.md) and skim Signal's [Double Ratchet Algorithm](https://signal.org/docs/specifications/doubleratchet/) sections 1 and 2 (45 min), then skim [`ratchet.rs`](../crates/pathweft-core/src/ratchet.rs) and [Protected Links v1](protected-links-spec.md).
5. **Day 5 — Threats & what breaks open networks (1.5 to 2 h):**
   - Read [The Sybil Attack](https://www.microsoft.com/en-us/research/publication/the-sybil-attack/), Douceur (1 h), and [bitchat whitepaper, section 8](https://github.com/permissionlesstech/bitchat/blob/main/WHITEPAPER.md#8-security-considerations) (20 min).
   - Write down how a hostile relay or a flood of fake nodes could hurt Pathweft, and check which caps and rate limits in [`discovery.rs`](../crates/pathweft-core/src/discovery.rs) and [`pathweft-node/`](../crates/pathweft-node/) already push back.

*Optional Week 2 if you work on internet direct connections (`pathweft-iroh-trial`):* read [Section 7](#7-internet-paths-and-nat-traversal) (Tailscale's NAT traversal guide + Ford et al. + Max Inden's libp2p hole-punching talk).

---

## 1. Fundamentals: what peer-to-peer means

*The big picture: how networks work when every device is both a user and a helper, with no central server keeping the clock or the truth.*

**Helps with:** the overall model of Pathweft nodes, [groups catch-up](group-messages-spec.md), and why [`discovery.rs`](../crates/pathweft-core/src/discovery.rs) separates protocol logic from I/O.

| Item | Level | Type | Time | Focus & why it matters |
|---|---|---|---|---|
| [What is libp2p](https://docs.libp2p.io/concepts/introduction/overview/) ([GitHub mirror](https://github.com/libp2p/docs/blob/master/content/concepts/introduction/overview.md)) | `Intro` | Docs | 15 min | Plain overview of how P2P differs from client-server and the core problems every P2P stack has to solve |
| [Network protocols, sans I/O](https://sans-io.readthedocs.io/) | `Core` | Article | 20 min | Explains why [`discovery.rs`](../crates/pathweft-core/src/discovery.rs) takes explicit timestamps and returns outputs instead of touching sockets or clocks |
| [The BitTorrent Protocol Specification, BEP 3](https://www.bittorrent.org/beps/bep_0003.html) | `Core` | Spec | 30 min | A small, successful P2P protocol that shows peers, trackers and piece exchange clearly |
| [Distributed Systems lecture series](https://www.youtube.com/playlist?list=PLeKd45zvjcDFUEv_ohr_HdUFe97RItdiB), Martin Kleppmann | `Deep dive` | Video | 7 h | Watch selectively: lectures on system models, clocks, broadcast and retries fit Pathweft best |
| [Lecture notes for that course](https://www.cl.cam.ac.uk/teaching/2122/ConcDisSys/dist-sys-notes.pdf) (University of Cambridge) | `Deep dive` | PDF | 4 h | The same course in 87 pages; use as a reference rather than reading cover to cover |

## 2. Multi-hop routing and mesh networks

*How a message hops from phone A through phone B to reach phone C when A and C cannot hear each other directly — without flooding every phone to death.*

**Helps with:** [`router.rs`](../crates/pathweft-core/src/router.rs), [`discovery.rs`](../crates/pathweft-core/src/discovery.rs), [`spread.rs`](../crates/pathweft-core/src/spread.rs), and [Discovery](discovery.md).

| Item | Level | Type | Time | Focus & why it matters |
|---|---|---|---|---|
| [This App Works Without Internet? (Jack Dorsey's BitChat)](https://www.youtube.com/watch?v=hdRn3DQ_C_Y), Better Stack | `Intro` | Video | 4 min | Quick visual tour of bitchat running on phones — watch before reading the whitepaper |
| [Briar: how it works](https://briarproject.org/how-it-works/) | `Intro` | Docs | 15 min | Messaging over Bluetooth, Wi-Fi and Tor with a mailbox for peers that are offline at different times |
| [Meshtastic mesh broadcast algorithm](https://meshtastic.org/docs/overview/mesh-algo/) | `Intro` | Docs | 20 min | Managed flooding, hop limits and next-hop learning for direct messages |
| [What is Meshtastic?](https://app.media.ccc.de/v/what-is-meshtastic), CCC | `Intro` | Video | 35 min | A hands-on view of an off-grid mesh in real use |
| [Understanding Reticulum](https://reticulum.network/manual/understanding.html) | `Core` | Docs | 1 h | Announce-based path finding where no node knows the full route, with bandwidth caps on announces |
| [bitchat whitepaper](https://github.com/permissionlesstech/bitchat/blob/main/WHITEPAPER.md) | `Core` | Whitepaper | 1.5 h | TTL-limited flooding, source routing when a path is known, fragmentation, and an honest list of what it does not protect |
| [bitchat for iOS and macOS](https://github.com/permissionlesstech/bitchat) and [bitchat for Android](https://github.com/permissionlesstech/bitchat-android) | `Core` | Code | Browse | Two public implementations of the bitchat whitepaper |
| [AODV, RFC 3561](https://www.rfc-editor.org/rfc/rfc3561) | `Deep dive` | Spec | 2 h | Read sections 1 to 6: on-demand route requests and replies, sequence numbers and route expiry — closest textbook model to [`discovery.rs`](../crates/pathweft-core/src/discovery.rs) |

## 3. Store-and-forward and delay-tolerant delivery

*How messages still get delivered when the other person is offline or out of range — by holding encrypted copies in an outbox, on a relay mailbox, or on devices moving between places.*

**Helps with:** [Outbox](outbox.md), [Inbox](inbox.md), [Relays and storage](relays-and-storage.md), [Relay mailbox spec](relay-mailbox-spec.md), [`pathweft-node/`](../crates/pathweft-node/), and [`pathweft-store/`](../crates/pathweft-store/).

| Item | Level | Type | Time | Focus & why it matters |
|---|---|---|---|---|
| [Relays and storage](relays-and-storage.md) and [Relay mailbox spec](relay-mailbox-spec.md) | `Core` | Pathweft docs | 1 h | How Pathweft's own mailbox works: deposit, pickup, acknowledgement, quotas and what the relay can still see |
| [bitchat whitepaper, section 6](https://github.com/permissionlesstech/bitchat/blob/main/WHITEPAPER.md#6-store-and-forward) | `Core` | Whitepaper | 30 min | Outbox, couriers, gossip sync and Nostr mailboxes compared side by side |
| [Delay-Tolerant Networking Architecture, RFC 4838](https://www.rfc-editor.org/rfc/rfc4838) | `Core` | Spec | 2 h | Read sections 1 to 3 first: custody, bundles and routing when no end-to-end path exists right now |
| [Efficient Routing in Intermittently Connected Mobile Networks: The Multiple-Copy Case](https://www.cs.uoi.gr/~epap/L05/downloads/lt/spyropoulos-multi.pdf), Spyropoulos, Psounis, Raghavendra (copy on a University of Ioannina course page) | `Deep dive` | Paper | 1.5 h | Spray and Wait — the copy-budget idea behind bounding how many devices carry a waiting message |

<details>
<summary><strong>Further reading: Disaster &amp; opportunistic DTN research (14 papers and field notes, grouped by theme)</strong> — optional deep dives when designing carry/custody or standalone relays</summary>

### Surveys & real-world emergency stacks

| Item | Type | Time | Why it matters |
|---|---|---|---|
| [Evaluating opportunistic networks in disaster scenarios](https://www.cl.cam.ac.uk/~ey204/pubs/2012_JNCA.pdf), Martin-Campillo et al. (2013) | Paper | 1.5 h | Good starting survey: compares opportunistic routing protocols side by side in realistic disaster scenarios |
| [An Experimental Evaluation of Delay-Tolerant Networking with Serval](https://jonashoechst.de/assets/papers/baumgaertner2016experimental.pdf), Baumgartner et al. (2016) | Paper | 1.5 h | Real Serval stack evaluated in practice: battery drain, merging islands and long chains |
| [Architecture for Responsive Emergency Communications Networks](https://www.kom.tu-darmstadt.de/papers/LAG+17.pdf), Lieser et al. (2017) | Paper | 1.5 h | DTN-MANET architecture, data prioritisation and humanitarian utility, with simulation and field results |

### Throwboxes & standalone hardware relays

| Item | Type | Time | Why it matters |
|---|---|---|---|
| [Capacity Enhancement using Throwboxes in DTNs](https://edify.cse.lehigh.edu/EdifyTeam/edifyTeamDocs/zhao.mass2006.pdf), Zhao et al. (2006) | Paper | 1.5 h | Foundational throwbox paper: stationary relays creating contact opportunities, placement and routing |
| [DTN7-ESP: A native DTN-based Communication System for ESP32 Microcontroller](https://www.kom.tu-darmstadt.de/assets/5879e113-0ac3-46da-aa51-462854f0dc63/ZOS25.pdf?download), Zobel et al. (2025) | Paper | 1 h | Bundle Protocol 7 running on an ESP32 throwbox — a concrete published design for a small standalone battery-powered relay box |

### Security, DoS & battery fairness in DTNs

| Item | Type | Time | Why it matters |
|---|---|---|---|
| [Introducing participatory fairness in emergency communication can support self-organization for survival](https://www.nature.com/articles/s41598-021-86635-y) (2021) | Paper | 1.5 h | Peer-to-peer emergency communication where battery fairness decides who can carry and forward |
| [RESCUE: A Resilient and Secure Device-to-Device Communication Framework for Emergencies](https://tuprints.ulb.tu-darmstadt.de/server/api/core/bitstreams/b01db9a8-893b-4648-82ae-c5b514988394/content), Stute et al. (2020) | Paper | 2 h | Epidemic routing with protection against Sybil, blackholing, dropping and impersonation |
| [SEDCOS: A Secure Device-to-Device Communication System for Disaster Scenarios](https://tuprints.ulb.tu-darmstadt.de/server/api/core/bitstreams/b6d8ab46-a6b0-4947-8565-89fe60c159b6/content), Kohnhauser et al. | Paper | 1.5 h | Flooding DoS mitigation, message prioritisation and role revocation in disaster DTNs |

### Field deployments, message ferries & data mules

| Item | Type | Time | Why it matters |
|---|---|---|---|
| [Mapping Palestine](https://www.levinger.net/josh/category/travel/mapping-palestine), Josh Levinger | Blog | 20 min | Field notes from an Iraq and Middle East mobile data conference, including a delay-tolerant network pitched as a data mule |
| [Delay Tolerant Disaster Communication with the One Laptop Per Child XO Laptop](https://idl.iscram.org/files/iland/2013/611_Iland_etal2013.pdf), Iland and Voita (2013) | Paper | 45 min | Ushahidi messages over mesh and internet, with delivery "cures" to stop nodes from re-sharing delivered copies |
| [CRIMP: Here Crisis Mapping Goes Offline](https://niloy-ganguly.github.io/PAPER/2019-CRIMP.pdf), Paul et al. (2019) | Paper | 2 h | Phones, Information Storage Boxes and vehicle data mules syncing an offline crisis map |
| [Coordinating Disaster Relief Operations Using Smart Phone/PDA Based Peer-to-Peer Communication](https://airccse.net/journal/jwmn/1212wmn03.pdf), Das Deb, Bose and Bandyopadhyay (2012) | Paper | 1 h | Disconnected operation with relief workers as message ferries, virtual star topology and peer exchange of field information |
| [Post-Disaster Resource Management using Peer-to-Peer Opportunistic Networks](https://stafflive.iimcal.ac.in/sites/all/files/sirg/4-3-post-disaster-post-disaster-resource.pdf), Das Deb and Bandyopadhyay (2014) | Paper | 1 h | Follow-up work: phones store offline information, form a virtual opportunistic network and sync when connectivity returns |
| [Tracking user-movement in opportunistic networks to support distributed query-response during disaster management](https://daneshyari.com/article/preview/5030080.pdf), Bandyopadhyay and Mukherjee (2016) | Paper | 45 min | Approximate location awareness for query-response when no end-to-end route exists |

</details>

## 4. Encryption, identity and forward secrecy

*How two devices prove who they are without a central account server, keep relays blind to message contents, scramble each radio hop, and rotate keys so stolen devices cannot unlock old messages.*

**Helps with:** [`crypto.rs`](../crates/pathweft-core/src/crypto.rs), [`contact.rs`](../crates/pathweft-core/src/contact.rs), [`link.rs`](../crates/pathweft-core/src/link.rs), [`ratchet.rs`](../crates/pathweft-core/src/ratchet.rs), [Sessions guide](sessions.md), and [Protected Links v1](protected-links-spec.md).

| Item | Level | Type | Time | Focus & why it matters |
|---|---|---|---|---|
| [Safety number updates](https://signal.org/blog/safety-number-updates/), Signal | `Intro` | Article | 10 min | Why people compare a code in person — the same idea behind Pathweft's 30-digit verification codes |
| libsodium [authenticated encryption](https://libsodium.gitbook.io/doc/public-key_cryptography/authenticated_encryption) | `Core` | Docs | 20 min | `crypto_box` (`X25519`, `XSalsa20`, `Poly1305`), which Pathweft's outer contact envelopes use |
| libsodium [sealed boxes](https://libsodium.gitbook.io/doc/public-key_cryptography/sealed_boxes) | `Core` | Docs | 15 min | Anonymous sends and why they give no sender authentication, which is why Pathweft authenticates inside the seal |
| [The Double Ratchet Algorithm](https://signal.org/docs/specifications/doubleratchet/), Signal | `Core` | Spec | 1.5 h | Read sections 1 and 2 first (with [Sessions guide](sessions.md)): the forward-secrecy ratchet implemented in [`ratchet.rs`](../crates/pathweft-core/src/ratchet.rs) |
| [The Noise Protocol Framework talk](https://app.media.ccc.de/v/34c3-9222-the_noise_protocol_framework), Trevor Perrin, 34C3 | `Intro` | Video | 32 min | Watch before the Noise spec: handshake patterns explained by their author (useful contrast with Pathweft's [`link.rs`](../crates/pathweft-core/src/link.rs) handshake) |
| [WireGuard paper](https://www.wireguard.com/papers/wireguard.pdf), Jason Donenfeld | `Deep dive` | Paper | 1.5 h | A small, real protocol built on Noise IK, with clear reasoning on DoS cookies and key rotation |
| [The Noise Protocol Framework](https://noiseprotocol.org/noise.html), Trevor Perrin | `Deep dive` | Spec | 3 h | Handshake patterns such as XX and X (used by bitchat); good reference when comparing hop-by-hop link handshakes |

## 5. Security of open networks

*What happens when an attacker joins an open mesh with fake devices, surrounds a victim, or watches traffic patterns even when messages are encrypted.*

**Helps with:** rate limits, caps and bounds in [`discovery.rs`](../crates/pathweft-core/src/discovery.rs), [`link.rs`](../crates/pathweft-core/src/link.rs), and [`pathweft-node/`](../crates/pathweft-node/).

| Item | Level | Type | Time | Focus & why it matters |
|---|---|---|---|---|
| [bitchat whitepaper, section 8](https://github.com/permissionlesstech/bitchat/blob/main/WHITEPAPER.md#8-security-considerations) | `Intro` | Whitepaper | 20 min | An honest list of metadata and linkability limits in a Bluetooth LE mesh |
| [DHT Security Extension, BEP 42](https://www.bittorrent.org/beps/bep_0042.html) | `Core` | Spec | 15 min | Tying node IDs to IP addresses to make targeted placement harder (shows how IP-based defenses differ from radio meshes) |
| [The Sybil Attack](https://www.microsoft.com/en-us/research/publication/the-sybil-attack/), John Douceur | `Core` | Paper | 1 h | Why cheap identities break any vote-by-node scheme |
| [Eclipse Attacks on Bitcoin's Peer-to-Peer Network](https://www.usenix.org/conference/usenixsecurity15/technical-sessions/presentation/heilman), Heilman et al. (paper and talk video) | `Deep dive` | Paper and video | 1.5 h | How an attacker isolates a node by owning all its neighbours (watch the talk video first) |

## 6. Local radios and platform code

*How Android, macOS and Linux actually move bytes between nearby phones and computers without a router or internet.*

**Helps with:** [`crates/pathweft-ble/`](../crates/pathweft-ble/), Android's [`BleTransport.kt`](../android/app/src/main/java/org/estudely/pathweft/BleTransport.kt), [`WifiAwareTransport.kt`](../android/app/src/main/java/org/estudely/pathweft/WifiAwareTransport.kt), [`WifiDirectTransport.kt`](../android/app/src/main/java/org/estudely/pathweft/WifiDirectTransport.kt), [Wi-Fi Aware design](android-wifi-aware-design.md), and [Wi-Fi Direct design](android-wifi-direct-design.md).

| Item | Level | Type | Time | Focus & why it matters |
|---|---|---|---|---|
| [Bluetooth Low Energy on Android](https://developer.android.com/develop/connectivity/bluetooth/ble/ble-overview) | `Intro` | Docs | 30 min | Central and peripheral roles, GATT, services and characteristics |
| [Android `BluetoothDevice` reference](https://developer.android.com/reference/android/bluetooth/BluetoothDevice) | `Core` | Docs | 15 min | Look up `createL2capChannel` and `createInsecureL2capChannel`, the calls behind Android L2CAP links |
| [Wi-Fi Aware overview](https://developer.android.com/develop/connectivity/wifi/wifi-aware) (Android) | `Core` | Docs | 25 min | Router-free Direct Wi-Fi discovery and data paths on Android 13+ without Location permission |
| [Wi-Fi Direct (P2P) overview](https://developer.android.com/develop/connectivity/wifi/wifip2p) (Android) | `Core` | Docs | 25 min | Pathweft's Direct Wi-Fi fallback for Android devices whose Wi-Fi chip lacks Wi-Fi Aware |
| [Core Bluetooth](https://developer.apple.com/documentation/corebluetooth) (Apple) | `Core` | Docs | 30 min | The macOS and iOS side, including L2CAP channels |

## 7. Internet paths and NAT traversal

*How Pathweft reaches contacts who are not nearby: through public Nostr relays today, and why direct phone-to-phone internet connections (`pathweft-iroh-trial`) need hole punching to get past home routers and mobile carriers.*

**Helps with:** [`internet/`](../crates/pathweft-core/src/internet/), [Internet over Nostr](internet-nostr-spec.md), [`pathweft-node/`](../crates/pathweft-node/) TCP links, and [`pathweft-iroh-trial/`](../crates/pathweft-iroh-trial/).

| Item | Level | Type | Time | Focus & why it matters |
|---|---|---|---|---|
| [Nostr NIPs](https://github.com/nostr-protocol/nips) ([NIP-01](https://github.com/nostr-protocol/nips/blob/master/01.md), [NIP-44](https://github.com/nostr-protocol/nips/blob/master/44.md), [NIP-59](https://github.com/nostr-protocol/nips/blob/master/59.md)) | `Core` | Spec | 30 min | Public relay protocol Pathweft uses for its internet path (read beside [Internet over Nostr](internet-nostr-spec.md); NIP-17 is also useful for comparing with bitchat) |
| [Introduction to WebRTC protocols](https://developer.mozilla.org/en-US/docs/Web/API/WebRTC_API/Protocols) (MDN) | `Intro` | Docs | 20 min | ICE, STUN and TURN explained in a few plain pages |
| [Hole punching with libp2p](https://www.youtube.com/watch?v=MCEEMrIRks8), Max Inden, Paris P2P Festival #1 | `Intro` | Video | 28 min | Visual walkthrough of decentralised hole punching by one of its implementers |
| [libp2p hole punching](https://docs.libp2p.io/concepts/nat/hole-punching/) ([GitHub mirror](https://github.com/libp2p/docs/blob/master/content/concepts/nat/hole-punching.md)) | `Core` | Docs | 20 min | AutoNAT, circuit relays and DCUtR in written form |
| [How NAT traversal works](https://tailscale.com/blog/how-nat-traversal-works), David Anderson | `Core` | Article | 1 h | STUN, simultaneous dials and relay fallback from a production system (very clear diagrams) |
| [Peer-to-Peer Communication Across Network Address Translators](https://bford.info/pub/net/p2pnat/), Ford, Srisuresh, Kegel | `Deep dive` | Paper | 1.5 h | The classic paper on UDP and TCP hole punching |

## 8. Vocabulary and contrast: DHTs and gossip

*Two famous P2P building blocks that Pathweft does **not** use today: a **DHT** (a shared phonebook spread across everyone instead of one server) and **gossip** (spreading broadcasts through a self-forming peer mesh). Read these to understand trade-offs and talk with people who build other P2P systems.*

**Helps with:** understanding why Pathweft uses local on-demand discovery instead of a global DHT, and comparing broadcast designs.

| Item | Level | Type | Time | Focus & why it matters |
|---|---|---|---|---|
| [Kademlia, Explained](https://www.youtube.com/watch?v=1QdKhNpsj8M), by YouTube channel "number 0" | `Intro` | Video | 24 min | Watch first: a visual walk through XOR lookups and k-buckets |
| [libp2p Kademlia DHT](https://docs.libp2p.io/concepts/discovery-routing/kaddht/) ([GitHub mirror](https://github.com/libp2p/docs/blob/master/content/concepts/discovery-routing/kaddht.md)) | `Intro` | Docs | 20 min | A modern Kademlia used for peer and content routing |
| [DHT Protocol, BEP 5](https://www.bittorrent.org/beps/bep_0005.html) | `Core` | Spec | 45 min | Kademlia as BitTorrent's Mainline DHT runs it, with KRPC messages |
| [Kademlia paper](https://pdos.csail.mit.edu/~petar/papers/maymounkov-kademlia-lncs.pdf), Maymounkov and Mazières | `Deep dive` | Paper | 1.5 h | XOR distance and k-buckets, the foundation of most DHTs in use |
| [Chord paper](https://pdos.csail.mit.edu/papers/chord:sigcomm01/chord_sigcomm.pdf), Stoica et al. | `Deep dive` | Paper | 1.5 h | Consistent hashing on a ring, the other classic DHT |
| [What is Publish/Subscribe](https://docs.libp2p.io/concepts/pubsub/overview/) ([GitHub mirror](https://github.com/libp2p/docs/blob/master/content/concepts/pubsub/overview.md)) (libp2p) | `Intro` | Docs | 30 min | Simple flooding versus a gossip mesh, explained step by step |
| [Gossipsub: A Gossip-Based Pubsub Protocol](https://www.youtube.com/watch?v=VEEEaf8B35w), Yiannis Psaras, Paris P2P #1 | `Intro` | Video | 34 min | Watch before the spec: an introduction from one of the paper's authors |
| [gossipsub v1.1 spec](https://github.com/libp2p/specs/blob/master/pubsub/gossipsub/gossipsub-v1.1.md) | `Deep dive` | Spec | 1.5 h | Peer scoring, backoff and other defences for an open relay network |
| [GossipSub: Attack-Resilient Message Propagation in the Filecoin and ETH2.0 Networks](https://arxiv.org/abs/2007.02754), Vyzovitis et al. | `Deep dive` | Paper | 1.5 h | The design and evaluation behind gossipsub v1.1 |

## Hands-on exercises

Do these after the matching section — each one turns reading into real intuition:

1. **Run every local demo** *(after Day 1 / Section 3).* Run [`scripts/demo.py`](../scripts/demo.py), [`scripts/discovery_demo.py`](../scripts/discovery_demo.py) and [`scripts/mailbox_demo.py`](../scripts/mailbox_demo.py) (with and without `--discovered`). For each, write one short paragraph on which processes talk to which and what each prints.
2. **Trace one message** *(after Section 2 & 4).* Follow a message from the CLI through [`pathweft-node`](../crates/pathweft-node/) into [`router.rs`](../crates/pathweft-core/src/router.rs), over a protected link, and into the recipient's inbox. Draw the path and mark every place it can be dropped or queued.
3. **Break discovery on purpose** *(after Section 2).* In a test, set hops to 1 and add a third node. Then flood route requests faster than `REQUEST_RATE_PER_SEC`. Record what the state machine does in each case.
4. **Compare with bitchat** *(after Section 2 & 4).* Write a one-page table comparing Pathweft and bitchat on packet size, hop limit, flooding versus route discovery, link encryption, forward secrecy, identity verification, store-and-forward and Nostr fallback.
5. **Threat model the mailbox** *(after Section 3 & 5).* Using the [relay mailbox spec](relay-mailbox-spec.md), list what a curious relay, a hostile transit node and someone who learns a deposit label can each see or do. Check each claim against a test in [`crates/pathweft-node/`](../crates/pathweft-node/).
6. **Build a toy DHT** *(after Section 8).* Using the [rust-libp2p examples](https://github.com/libp2p/rust-libp2p/tree/master/examples) (start with `kad-ipfs`), run a Kademlia lookup, then explain in a few lines why Pathweft finds routes on demand instead.
7. **Two radios** *(after Section 6).* With two Linux machines or a Mac and an Android phone, run the BLE demos in [`scripts/`](../scripts/) and measure how long one message takes over one BLE hop and over two.

Pathweft has had informal reviews and parser fuzzing, **not** a formal independent cryptographic audit yet. Use test identities and test traffic only.
