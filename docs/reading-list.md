# Peer-to-peer reading list

This list is for someone new to peer-to-peer networking who will work on Pathweft. Start with the first-week path. Each later section says which part of Pathweft it helps with, so you can read the code beside it.

Times are rough reading or watching estimates. Links were checked on 14 December 2026, with section 4 additions checked on 1 January 2027.

## How Pathweft fits together

Read the [README](../README.md) and the [relay mailbox guide](relay-mailbox.md) first. Then keep these code paths open while you read:

| Part | Where | What it does |
|---|---|---|
| Message crypto | `crates/pathweft-core/src/crypto.rs` | libsodium `crypto_box` envelopes between pinned contacts, and sealed boxes for anonymous sends |
| Contacts | `crates/pathweft-core/src/contact.rs` | QR contact cards and out-of-band verification codes |
| Forwarding | `crates/pathweft-core/src/router.rs` | Hop limits, duplicate suppression and next-hop routes |
| Route discovery | `crates/pathweft-core/src/discovery.rs` | A clock-free state machine: hellos, route requests, link costs, rate limits and sealed hops |
| Node service | `crates/pathweft-node/` | TCP links, outbox, inbox, receipts and the relay mailbox |
| Bluetooth LE | `crates/pathweft-ble/` | Carries node frames over an LE L2CAP channel on Linux and macOS |
| Android | `android/` and `crates/pathweft-android/` | The same Rust node behind a JNI bridge |

Pathweft does not use a DHT, gossipsub or the Noise framework today. Those sections are here because they are the standard vocabulary of the field, and because comparing them with Pathweft's choices is the fastest way to understand why Pathweft is built the way it is.

## First week

1. **Day 1:** [bitchat whitepaper](https://github.com/permissionlesstech/bitchat/blob/main/WHITEPAPER.md) (1.5 h). It is the closest public design to Pathweft: phones relaying encrypted messages over Bluetooth LE with hop limits, store-and-forward and pinned identities.
2. **Day 1:** the Pathweft README and [relay mailbox guide](relay-mailbox.md) (1 h). Run `python3 scripts/demo.py` and `python3 scripts/mailbox_demo.py --discovered`.
3. **Day 2:** [Peer-to-Peer Communication Across Network Address Translators](https://bford.info/pub/net/p2pnat/), Ford, Srisuresh and Kegel (1.5 h), then [How NAT traversal works](https://tailscale.com/blog/how-nat-traversal-works) from Tailscale (1 h).
4. **Day 3:** [AODV, RFC 3561](https://www.rfc-editor.org/rfc/rfc3561), sections 1 to 6 (2 h). Read it beside `discovery.rs`, since Pathweft also finds routes on demand with flooded requests and replies.
5. **Day 3:** [Meshtastic mesh broadcast algorithm](https://meshtastic.org/docs/overview/mesh-algo/) (20 min). A short, concrete example of hop limits and managed flooding.
6. **Day 4:** libsodium [authenticated encryption](https://libsodium.gitbook.io/doc/public-key_cryptography/authenticated_encryption) and [sealed boxes](https://libsodium.gitbook.io/doc/public-key_cryptography/sealed_boxes) (45 min), then read `crypto.rs`.
7. **Day 5:** [The Sybil Attack](https://www.microsoft.com/en-us/research/publication/the-sybil-attack/), Douceur (1 h). Then write down how a hostile relay or a flood of fake nodes could hurt Pathweft, and which limits in `discovery.rs` and the mailbox already push back.

Videos for the week: [Kademlia, Explained](https://www.youtube.com/watch?v=1QdKhNpsj8M) (number 0), [Hole punching with libp2p](https://www.youtube.com/watch?v=MCEEMrIRks8) (Max Inden, Paris P2P Festival), and [What is Meshtastic?](https://app.media.ccc.de/v/what-is-meshtastic) (35 min, CCC).

## 1. Fundamentals: what peer-to-peer means

Helps with: the overall model of nodes that are both clients and relays.

| Item | Type | Time | Why it matters |
|---|---|---|---|
| [What is libp2p](https://docs.libp2p.io/concepts/introduction/overview/) | Docs | 20 min | A plain overview of how P2P differs from client-server, and the problems every P2P stack has to solve |
| [Distributed Systems lecture series](https://www.youtube.com/playlist?list=PLeKd45zvjcDFUEv_ohr_HdUFe97RItdiB), Martin Kleppmann | Video | 7 h | Clocks, failure, broadcast and retries. Lectures on system models and broadcast fit Pathweft best |
| [Lecture notes for that course](https://www.cl.cam.ac.uk/teaching/2122/ConcDisSys/dist-sys-notes.pdf) (University of Cambridge) | PDF | 4 h | The same course in 87 pages, good for reference |
| [The BitTorrent Protocol Specification, BEP 3](https://www.bittorrent.org/beps/bep_0003.html) | Spec | 30 min | A small, successful P2P protocol that shows peers, trackers and piece exchange |

## 2. NAT traversal and links

Helps with: TCP links in `pathweft-node`, LAN discovery, and why local links matter when the internet is not reachable.

| Item | Type | Time | Why it matters |
|---|---|---|---|
| [Peer-to-Peer Communication Across Network Address Translators](https://bford.info/pub/net/p2pnat/), Ford, Srisuresh, Kegel | Paper | 1.5 h | The classic explanation of UDP and TCP hole punching |
| [How NAT traversal works](https://tailscale.com/blog/how-nat-traversal-works), David Anderson | Article | 1 h | STUN, simultaneous dials and relay fallback, from a production system |
| [Introduction to WebRTC protocols](https://developer.mozilla.org/en-US/docs/Web/API/WebRTC_API/Protocols) (MDN) | Docs | 20 min | ICE, STUN and TURN in a few pages |
| [libp2p hole punching](https://docs.libp2p.io/concepts/nat/hole-punching/) | Docs | 20 min | AutoNAT, circuit relays and DCUtR, a fully decentralised approach |
| [Hole punching with libp2p](https://www.youtube.com/watch?v=MCEEMrIRks8), Max Inden, Paris P2P Festival #1 | Video | 30 min | The same ideas, explained by one of the implementers |

## 3. Multi-hop routing and mesh networks

Helps with: `router.rs` and `discovery.rs`, which carry the core of Pathweft's forwarding.

| Item | Type | Time | Why it matters |
|---|---|---|---|
| [bitchat whitepaper](https://github.com/permissionlesstech/bitchat/blob/main/WHITEPAPER.md) | Whitepaper | 1.5 h | TTL-limited flooding, source routing when a path is known, fragmentation, and the protocol's own list of what it does not protect |
| [bitchat for iOS and macOS](https://github.com/permissionlesstech/bitchat) and [bitchat for Android](https://github.com/permissionlesstech/bitchat-android) | Code | Browse | Two public implementations of the whitepaper |
| [AODV, RFC 3561](https://www.rfc-editor.org/rfc/rfc3561) | Spec | 2 h | On-demand route requests and replies, sequence numbers, and route expiry |
| [Meshtastic mesh broadcast algorithm](https://meshtastic.org/docs/overview/mesh-algo/) | Docs | 20 min | Managed flooding, hop limits and next-hop learning for direct messages |
| [Understanding Reticulum](https://reticulum.network/manual/understanding.html) | Docs | 1 h | Announce-based path finding where no node knows the full route, with bandwidth caps on announces |
| [Briar: how it works](https://briarproject.org/how-it-works/) | Docs | 15 min | Messaging over Bluetooth, Wi-Fi and Tor with a mailbox for peers that are offline at different times |
| [What is Meshtastic?](https://app.media.ccc.de/v/what-is-meshtastic), CCC | Video | 35 min | A hands-on view of an off-grid mesh in use |
| [This App Works WITHOUT Internet?! (Jack Dorsey's BitChat)](https://www.youtube.com/watch?v=hdRn3DQ_C_Y), Better Stack | Video | 10 min | A quick look at bitchat running on phones before you read the whitepaper |

## 4. Store-and-forward and delay-tolerant delivery

Helps with: the outbox, inbox, delivery receipts and the relay mailbox.

| Item | Type | Time | Why it matters |
|---|---|---|---|
| [Relay mailbox guide](relay-mailbox.md) | Pathweft doc | 1 h | Deposit, pickup, acknowledgment, quotas and what the relay can still see |
| [Delay-Tolerant Networking Architecture, RFC 4838](https://www.rfc-editor.org/rfc/rfc4838) | Spec | 2 h | Custody, bundles and routing when no end-to-end path exists right now |
| [Efficient Routing in Intermittently Connected Mobile Networks: The Multiple-Copy Case](https://www.cs.uoi.gr/~epap/L05/downloads/lt/spyropoulos-multi.pdf), Spyropoulos, Psounis, Raghavendra (copy on a University of Ioannina course page) | Paper | 1.5 h | Spray and Wait, the copy-budget idea behind bitchat's couriers |
| bitchat whitepaper, section 6 | Whitepaper | 30 min | Outbox, couriers, gossip sync and Nostr mailboxes side by side |
| [Coordinating Disaster Relief Operations Using Smart Phone/PDA Based Peer-to-Peer Communication](https://airccse.net/journal/jwmn/1212wmn03.pdf), Das Deb, Bose and Bandyopadhyay (2012) | Paper | 1 h | Disconnected operation with relief workers as message ferries, virtual star topology and peer exchange of field information |
| [Post-Disaster Resource Management using Peer-to-Peer Opportunistic Networks](https://stafflive.iimcal.ac.in/sites/all/files/sirg/4-3-post-disaster-post-disaster-resource.pdf), Das Deb and Bandyopadhyay (2014) | Paper | 1 h | Phones store offline information, form a virtual opportunistic network and update stored information when connectivity is detected |
| [Introducing participatory fairness in emergency communication can support self-organization for survival](https://www.nature.com/articles/s41598-021-86635-y) (2021) | Paper | 1.5 h | Peer-to-peer emergency communication where battery fairness decides who can carry and forward |
| [Mapping Palestine](https://www.levinger.net/josh/category/travel/mapping-palestine), Josh Levinger | Blog | 20 min | Field notes from an Iraq and Middle East mobile data conference, including a delay tolerant network pitched as a data mule |
| [Architecture for Responsive Emergency Communications Networks](https://www.kom.tu-darmstadt.de/papers/LAG+17.pdf), Lieser et al. (2017) | Paper | 1.5 h | DTN-MANET architecture, data prioritisation and humanitarian utility, with simulation and field results |
| [An Experimental Evaluation of Delay-Tolerant Networking with Serval](https://jonashoechst.de/assets/papers/baumgaertner2016experimental.pdf), Baumgartner et al. (2016) | Paper | 1.5 h | Real Serval stack evaluated, battery drain, merging islands and long chains |
| [RESCUE: A Resilient and Secure Device-to-Device Communication Framework for Emergencies](https://tuprints.ulb.tu-darmstadt.de/server/api/core/bitstreams/b01db9a8-893b-4648-82ae-c5b514988394/content), Stute et al. (2020) | Paper | 2 h | Epidemic routing with protection against Sybil, blackholing, dropping and impersonation |
| [SEDCOS: A Secure Device-to-Device Communication System for Disaster Scenarios](https://tuprints.ulb.tu-darmstadt.de/server/api/core/bitstreams/b6d8ab46-a6b0-4947-8565-89fe60c159b6/content), Kohnhauser et al. | Paper | 1.5 h | Flooding DoS mitigation, message prioritisation and role revocation in disaster DTNs |
| [CRIMP: Here Crisis Mapping Goes Offline](https://niloy-ganguly.github.io/PAPER/2019-CRIMP.pdf), Paul et al. (2019) | Paper | 2 h | Phones, Information Storage Boxes and vehicle data mules syncing an offline crisis map |
| [Evaluating opportunistic networks in disaster scenarios](https://www.cl.cam.ac.uk/~ey204/pubs/2012_JNCA.pdf), Martin-Campillo et al. (2013) | Paper | 1.5 h | Opportunistic routing protocols compared in realistic disaster scenarios |
| [Tracking user-movement in opportunistic networks to support distributed query-response during disaster management](https://daneshyari.com/article/preview/5030080.pdf), Bandyopadhyay and Mukherjee (2016) | Paper | 45 min | Approximate location awareness for query-response when no end-to-end route exists |
| [Delay Tolerant Disaster Communication with the One Laptop Per Child XO Laptop](https://idl.iscram.org/files/iland/2013/611_Iland_etal2013.pdf), Iland and Voita (2013) | Paper | 45 min | Ushahidi messages over mesh and internet, with delivery cures to stop re-sharing |
| [DTN7-ESP: A native DTN-based Communication System for ESP32 Microcontroller](https://www.kom.tu-darmstadt.de/assets/5879e113-0ac3-46da-aa51-462854f0dc63/ZOS25.pdf?download), Zobel et al. (2025) | Paper | 1 h | Bundle Protocol 7 on an ESP32 throwbox, the closest published cousin of a pebble relay |
| [Capacity Enhancement using Throwboxes in DTNs](https://edify.cse.lehigh.edu/EdifyTeam/edifyTeamDocs/zhao.mass2006.pdf), Zhao et al. (2006) | Paper | 1.5 h | Classic throwbox placement and routing, stationary relays creating contact opportunities |

## 5. Encryption, identity and trust

Helps with: `crypto.rs`, `contact.rs`, contact pinning and the mailbox credentials.

| Item | Type | Time | Why it matters |
|---|---|---|---|
| libsodium [authenticated encryption](https://libsodium.gitbook.io/doc/public-key_cryptography/authenticated_encryption) | Docs | 20 min | `crypto_box`: X25519, XSalsa20 and Poly1305, which Pathweft envelopes use |
| libsodium [sealed boxes](https://libsodium.gitbook.io/doc/public-key_cryptography/sealed_boxes) | Docs | 15 min | Anonymous sends and why they give no sender authentication, which is why Pathweft authenticates inside the seal |
| [Safety number updates](https://signal.org/blog/safety-number-updates/), Signal | Article | 10 min | Why people compare a number in person, the same idea as Pathweft's verification codes |
| [The Noise Protocol Framework](https://noiseprotocol.org/noise.html), Trevor Perrin | Spec | 3 h | Handshake patterns such as XX and X, which bitchat uses, and the forward secrecy Pathweft's static boxes do not give |
| [The Noise Protocol Framework talk](https://app.media.ccc.de/v/34c3-9222-the_noise_protocol_framework), Trevor Perrin, 34C3 | Video | 32 min | The framework explained by its author |
| [WireGuard paper](https://www.wireguard.com/papers/wireguard.pdf), Jason Donenfeld | Paper | 1.5 h | A small, real protocol built on Noise IK, with clear reasoning on DoS cookies and key rotation |

## 6. Security of open networks

Helps with: rate limits, caps and bounds in `discovery.rs` and the mailbox, and the threat model in general.

| Item | Type | Time | Why it matters |
|---|---|---|---|
| [The Sybil Attack](https://www.microsoft.com/en-us/research/publication/the-sybil-attack/), John Douceur | Paper | 1 h | Why cheap identities break any vote-by-node scheme |
| [Eclipse Attacks on Bitcoin's Peer-to-Peer Network](https://www.usenix.org/conference/usenixsecurity15/technical-sessions/presentation/heilman), Heilman et al. (paper and talk video) | Paper and video | 1.5 h | How an attacker isolates a node by owning all its neighbours |
| [DHT Security Extension, BEP 42](https://www.bittorrent.org/beps/bep_0042.html) | Spec | 15 min | Tying node IDs to IP addresses to make targeted placement harder |
| bitchat whitepaper, section 8 | Whitepaper | 20 min | An honest list of metadata and linkability limits in a BLE mesh |

## 7. DHTs and gossip, for vocabulary and contrast

Helps with: understanding the designs Pathweft does not use, and talking with people who build them.

| Item | Type | Time | Why it matters |
|---|---|---|---|
| [Kademlia paper](https://pdos.csail.mit.edu/~petar/papers/maymounkov-kademlia-lncs.pdf), Maymounkov and Mazières | Paper | 1.5 h | XOR distance and k-buckets, the base of most DHTs in use |
| [Chord paper](https://pdos.csail.mit.edu/papers/chord:sigcomm01/chord_sigcomm.pdf), Stoica et al. | Paper | 1.5 h | Consistent hashing on a ring, the other classic DHT |
| [DHT Protocol, BEP 5](https://www.bittorrent.org/beps/bep_0005.html) | Spec | 45 min | Kademlia as BitTorrent's Mainline DHT runs it, with KRPC messages |
| [libp2p Kademlia DHT](https://docs.libp2p.io/concepts/discovery-routing/kaddht/) | Docs | 20 min | A modern Kademlia used for peer and content routing |
| [Kademlia, Explained](https://www.youtube.com/watch?v=1QdKhNpsj8M), number 0 | Video | 20 min | A visual walk through lookups and buckets |
| [What is Publish/Subscribe](https://docs.libp2p.io/concepts/pubsub/overview/) (libp2p) | Docs | 30 min | Flooding versus a gossip mesh, explained step by step |
| [gossipsub v1.1 spec](https://github.com/libp2p/specs/blob/master/pubsub/gossipsub/gossipsub-v1.1.md) | Spec | 1.5 h | Peer scoring, backoff and other defences for an open relay network |
| [GossipSub: Attack-Resilient Message Propagation in the Filecoin and ETH2.0 Networks](https://arxiv.org/abs/2007.02754), Vyzovitis et al. | Paper | 1.5 h | The design and evaluation behind gossipsub v1.1 |
| [Gossipsub: A Gossip-Based Pubsub Protocol](https://www.youtube.com/watch?v=VEEEaf8B35w), Yiannis Psaras, Paris P2P #1 | Video | 30 min | An introduction from one of the paper's authors |
| [Nostr NIPs](https://github.com/nostr-protocol/nips) | Spec | 30 min | Relay-based messaging that bitchat uses as its internet fallback; read NIP-01 and NIP-17 |

## 8. Bluetooth LE and platform code

Helps with: `crates/pathweft-ble/` and the Android `BleTransport`.

| Item | Type | Time | Why it matters |
|---|---|---|---|
| [Bluetooth Low Energy on Android](https://developer.android.com/develop/connectivity/bluetooth/ble/ble-overview) | Docs | 30 min | Central and peripheral roles, GATT, services and characteristics |
| [Android `BluetoothDevice` reference](https://developer.android.com/reference/android/bluetooth/BluetoothDevice) | Docs | 15 min | Look up `createL2capChannel` and `createInsecureL2capChannel`, the calls behind Android L2CAP links |
| [Core Bluetooth](https://developer.apple.com/documentation/corebluetooth) (Apple) | Docs | 30 min | The macOS and iOS side, including L2CAP channels |
| [Network protocols, sans I/O](https://sans-io.readthedocs.io/) | Article | 20 min | Why `discovery.rs` takes explicit timestamps and returns outputs instead of touching sockets or clocks |

## Hands-on exercises

1. **Run every demo.** Run `scripts/demo.py`, `scripts/discovery_demo.py` and both mailbox demos. For each, write one paragraph on which processes talk to which and what each prints.
2. **Trace one message.** Follow a message from the CLI through `pathweft-node` into `router.rs`, out over a link and into the recipient's inbox. Draw the path and note every place it can be dropped.
3. **Break discovery on purpose.** In a test, set hops to 1 and add a third node. Then flood route requests faster than `REQUEST_RATE_PER_SEC`. Record what the state machine does in each case.
4. **Compare with bitchat.** Write a one-page table comparing Pathweft and bitchat on packet size, hop limit, flooding versus route discovery, encryption, identity verification and store-and-forward.
5. **Threat model the mailbox.** Using the relay mailbox guide, list what a curious relay, a hostile transit node and someone who learns a deposit label can each see or do. Check each claim against a test in `crates/pathweft-node/`.
6. **Build a toy DHT.** Using the [rust-libp2p examples](https://github.com/libp2p/rust-libp2p/tree/master/examples) (start with `kad-ipfs`), run a Kademlia lookup, then explain in a few lines why Pathweft finds routes on demand instead.
7. **Two radios.** With two Linux machines or a Mac and an Android phone, run the BLE demos in `scripts/` and measure how long one message takes over one BLE hop and over two.

The protocol has not had an independent security review. Use test identities and test traffic only.
