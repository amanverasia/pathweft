# Discovery and routing — design decisions

**What this is.** The owner's decisions on how Pathweft devices find each other and choose routes, in plain language. Technical detail is in [discovery-spec](discovery-spec.md); manual routes are described in [protocol](protocol.md).

**Status, 1 Dec 2026 (decision 9 enforced in the node, 4 Dec; neighbours on the local network built 17 Dec).** Decisions 1–9 are decided (8 and 9 on 1 Dec 2026, D-8). Step 1 of decision 4 (local on-demand discovery, off unless enabled) is implemented and tested on desktop loopback, between Android 17 and desktop nodes on emulator links, and through both phone Bluetooth relays (zero-route discovery through a phone passed 22 Nov). **Neighbours on the local network** (the first later step, E-18 step 1, 17 Dec 2026): phones and computers on one Wi-Fi find each other by a local signal carrying a port and a fresh nonce and their links join discovery like Bluetooth links, Wi-Fi preferred; tested on loopback in one process and between two desktop processes, not yet on two real phones ([spec](discovery-spec.md#neighbours-on-the-local-network-e-18-step-1-17-december-2026)). The private directory, public-infrastructure announcements and relay credit (decisions 4 and 6) are decided but not built. The later steps are engineering item E-18 in [PENDING](../PENDING.md).

## Decided

1. **Scope.** Design addressing and routing so they can grow to large scale ("new internet" ambition), but build and test local-first: a home, a street, an event of a few dozen devices.
2. **Announcement privacy.** Personal devices (phones, laptops) announce themselves anonymously by default, using rotating codes that only their contacts can recognise. Infrastructure devices (a Pi relay, rooftop relays, internet gateways, LoRa stations) can be explicitly marked public so they can be found. Public "find people nearby" features are opt-in later. Relays on discovered paths cannot see sender or recipient IDs, keys or message IDs: each hop is sealed to the destination (manually configured routes still expose them).
3. **Many networks, best path.** Every usable network is a link type (Bluetooth LE and Wi-Fi/LAN now; LoRa next; Thread so a home smart-bulb mesh carries traffic unmodified; later ESP32 firmware and maybe Zigbee). Each link has a cost (speed, delay, reliability, battery), and routing picks the best overall path, possibly mixing link types. Only the owner's own devices and networks are used.
4. **How routes are learned: hybrid plus a private directory.**
   - **Neighbours** are known through cheap anonymous "I'm here" signals.
   - **Public infrastructure** announces itself proactively and forms a known backbone.
   - **Personal devices** are found on demand: a route request carries the contact's rotating code, which only that contact recognises; relays forward it without learning who it is for. Found paths are cached.
   - **Private directory** (once a backbone exists): a DHT on the backbone, like the BitTorrent DHT but storing only disguised, encrypted, signed, short-lived "how to reach me" records, as Tor onion services do (daily blinded keys). Contacts find each other in a few steps; observers learn nothing linkable.
   - Build order: local on-demand discovery first (works with no infrastructure), then the private directory.
   - Flooding remains only a fallback for tiny or emergency networks.

5. **What "best path" means.** Default: reliable first, then fast; plugged-in relays (Pi, bulbs, routers) preferred over battery-powered devices; slow radios (LoRa, Thread) used when needed rather than by default. Apps can request a different preference per message, e.g. "fastest, any path" for emergency alerts, "trusted relays only" for private chat, "cheapest, no rush" for sensor logs.

6. **Relay fairness and credit (staged; credit and accounting decided, not built).**
   - **Safety floor: adaptive limits.** Plugged-in infrastructure relays generously; phones on battery relay modestly within a small configurable share of battery/data and stop when low; your own contacts' messages get priority; owners can see what was relayed, and on computers and relay devices switch relaying off (the Android app always relays, D-108).
   - **First stage: neighbour credit, BitTorrent-style** (decided, not built). Each device relays more generously for neighbours that relay for it. Pairwise scores, no ledger, works offline. Scores are tied to separate **relay identities** that cannot be linked to the personal contact identity.
   - **Built for growth: a relay-accounting layer** so a wider credit system can be added without redesign.
   - **Later, opt-in:** a kudos-style ledger run collectively by the backbone, and/or cryptocurrency settlement to reward infrastructure owners. Never required just to send a message. Known risks to design for: double-spending while offline, reward farming with fake relays (as seen with Helium), and legal/tax treatment of tokens.

7. **Android opt-in (decided 18 November 2026).** The Android app gets an explicit "Find routes automatically" switch (off by default when built; **on by default since D-49, 14 December 2026**, in the same change as E-41). When on, its Bluetooth links join discovery as they connect and disconnect, without restarting the node. **Since E-18 step 1 (17 December 2026)** the same switch, with Protected Links on, also lets the phone announce itself on its Wi-Fi and link to the Pathweft devices it hears there, as they come and go.
8. **Anonymous codes (decided 1 December 2026, D-8 C1 and U1).** Route requests already use a fresh random value every time, and the private directory will use daily blinded keys (decision 4). A neighbour's "I'm here" link code is made when a link comes up and lasts as long as the link: on a configured LAN link that is until the node restarts. It does **not** change on a timer for now. Under Protected Links only the neighbour at the other end sees it; on a legacy link anyone listening can (S-13, which ends with Phase 5). A new code drops every path through that link. Mac and Linux Bluetooth advertise from fixed hardware addresses, which a timer would not hide. Every Pathweft device advertises the same Bluetooth service ID, so a scanner can tell one is nearby and follow it while it advertises. This is accepted as a known limit (S-28), to be revisited with the directory or beacon design.

9. **Public relays (decided 1 December 2026, D-8 P1 and P2).** Only a **dedicated relay device** (a Pi, a rooftop box) may be marked public. A personal phone or laptop never is, because its public key is its contact identity and it would announce that to every neighbour. A laptop that should also relay runs a second, separate relay node with its own identity. **Enforced since E-19 (4 December 2026):** a node with `public_relay` on refuses to start if it has any pinned contact or app grant, and while running it refuses to pin a contact or to approve or take app access; a fresh, empty node can be a public relay. The errors give counts only ([desktop](desktop.md#public-relay-rule)). A relay is **trusted only by saving its key**, from a card, QR code or invite, as mailbox invites carry it today. "Trusted relays only" (decision 5) means relays whose key the person has saved. Relays not saved may still carry sealed traffic, which they cannot read, but never count as trusted. There is no central list, which keeps "no central gatekeeper". The contents of public relay announcements are settled in their own spec (E-18). **Correction (1 December 2026, D-9):** on a phone the Protected Links handshake does not check a relay's key: phones never set an expected peer ([protected links](protected-links-spec.md), N-1). It is the mailbox exchange that checks the saved relay key. On the desktop a node configured with the relay's key also checks it at the link.

## Known limits of the privacy design

Timing of lookups, radio hardware fingerprints, and fake-identity (Sybil) floods of the directory are not solved by the above and need separate defences. On a discovered path a relay still sees a label, message sizes and timing, and can link a pair's messages while the label lives (hop frames are rate-limited per label and direction since E-5, 24 Nov 2026); manual routes still reveal both IDs. Every Pathweft device advertises the same Bluetooth service ID (decision 8, S-28). See the [spec](discovery-spec.md#known-limits).

## Open questions

One at the decision level, below. The later steps, in decision 4's order, are engineering item E-18 in [PENDING](../PENDING.md).

### A path to everyone, always (D-57)

Raised by the owner on 16 December 2026, while the new Network screen was designed: "i want there to be a path always". Put off on purpose, to be picked up later. Nothing is decided.

**What it means, as we understood it:** the phone knows at any time who is in reach and over which path, also when nobody looks at the screen and nothing has to be sent. No software can make a path when no chain of devices connects two phones. So "always a path" means "always looking, and keeping what was found".

**How it is today**
- The links to the devices nearby are kept up all the time, with a greeting every 30 seconds.
- A path to a person is looked for only when there is something to send (decision 4).
- A path is forgotten after 10 minutes without use.
- Someone who comes back into reach is found within a second or two, but only if a message waits for them (E-56).

**What it would bring:** the app can say who is in reach without looking first, the first message leaves at once, and "Jonas is in reach now" becomes possible.

**What it costs**
- **Battery.** With the screen off, Android lets the phone sleep, and our timers stand still (E-53). Always looking means waking it up.
- **Load.** Every device in the network passes a search on. With 5 phones and 4 contacts each, that is little. With 30 phones and 10 contacts each, one search per contact every 10 minutes makes 300 searches in 10 minutes, and each one goes through most of the phones.
- **Places.** A device in between keeps at most 32 paths per neighbour and 256 in all. Paths that are always open take these places all the time.
- **Privacy.** A contact's phone answers a search. So your contacts could see all day whether you are in reach, and you could see it of them. Before the new Network screen this showed only when you wrote to each other. With it, a contact who opens that screen sees it too, because your phone answers the search. "Always" makes it continuous. A blocked person gets no answer. Devices nearby would also see regular searches, though not for whom.

| Option | How it works | For and against |
|---|---|---|
| A. While you look | Searches only while the Network screen is open. Built with the new design | Cheapest. The app does not know who is in reach until you open it |
| B. Keep and notice | Keeps every path that was found open with a tiny sealed sign of life, and searches again only when something changes: a new device nearby, or a path that broke | Nearly always right, far fewer searches than C. Contacts see each other's presence. Takes up paths on the devices in between |
| C. Always search | Searches for everyone every few minutes | Simple. The load grows with every phone and every contact |
| D. Quiet announcements | Every phone sends one short signal now and then, and the others pass it on. It holds a changing code for each contact that only this contact recognises | One signal per phone, not one search per contact. Fits decision 2 (anonymous announcements). Strangers see random numbers, contacts see each other's presence. New: it has to be designed and reviewed |

**How bitchat does it** (looked up on 16 December 2026: iPhone 2.2.2, Android 2.2.0). Every phone [announces itself](https://github.com/permissionlesstech/bitchat/blob/main/WHITEPAPER.md#45-presence) all the time, passed on over up to 7 hops. An iPhone does it every 4 seconds while alone and every 15 to 30 seconds when connected, and whoever was not heard for 60 seconds counts as gone. Android is more sparing: every 30 seconds, in the background only every 1 to 5 minutes depending on the battery, and gone after 3 minutes. So everyone always knows who is around. The price is privacy: the announcement carries the nickname and the permanent keys in the clear, and their whitepaper calls metadata "the weakest part of this design". They have a [draft](https://github.com/permissionlesstech/bitchat/blob/main/docs/PEER-ID-ROTATION.md) with an ID that changes every hour and codes that only mutual favourites recognise. It is not in use yet, and Android has no code for it. Option D is the same idea. The [Knit research](research/research-knit.md) suggested it as well.

**Recommendation (made more exact on 16 December 2026):** B, but only for the people the owner picks, with a switch on each person: "Always keep a path". Everyone else is looked for while the Network screen is open or when something is sent. This keeps battery, load and the loss of privacy small, and it answers the first two questions below in one step. It is not proven yet. D is worth comparing, because it needs far fewer signals in a crowd.

**When no chain of devices connects two people,** none of the options helps. A device that is always on does: it passes messages on day and night, and as a relay it holds sealed copies until the other person is back (the [mailbox](relay-mailbox-spec.md), already built). Phones that carry other people's messages, as bitchat's iPhone app and Knit have them, would go against the decision of 18 November 2026 that personal devices never hold others' packets.

**Before deciding**
1. Compare the options in the simulated network of the discovery tests, with 5, 30 and 100 phones.
2. Compare the battery use of A and B on two real phones over one night (H-6).

**Questions for the owner**
1. May your contacts see at any time that you are in reach?
2. For all your people, or only for those you choose?
3. How much battery may it cost in a day?
