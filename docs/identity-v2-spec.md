# Two-key identity (identity v2) — specification

Each Pathweft identity has two keys: an **X25519 key for encryption and its own Ed25519 key for signing, with no key reuse**. This document pins the byte-level details.

Status, 22 November 2026: implemented (owner decision 19 Nov 2026, [groups.md](groups.md) item 7) and in use on the desktop and Pi test nodes (21 Nov), the Android emulator and, as fresh installs, the Pixel 9a and Moto g52 (22 Nov). The Ed25519 half is used by [Protected Links](protected-links-spec.md) (a public relay proves its key) and is reserved for signed membership logs and forwarded group messages ([groups](groups.md)); message encryption still uses the X25519 half only. Old single-key identities, cards and saved settings stopped working; nothing outside the lab used them.

Related: [forward secrecy](forward-secrecy-spec.md), [contacts](contacts.md), [protocol](protocol.md).

## Keys

- An identity is created from one random 32-byte **seed**. Two independent keys are derived with HKDF-SHA256 (libsodium `crypto_kdf_hkdf_sha256_*`; salt 32 zero bytes; separate info strings):
  - X25519 secret key: `HKDF(seed, info = "pathweft/identity/x25519/v2")`, 32 bytes. libsodium clamps it as usual.
  - Ed25519 signing seed: `HKDF(seed, info = "pathweft/identity/ed25519/v2")`, 32 bytes, expanded by libsodium (`crypto_sign_seed_keypair`).
  The two keys are independent, one job each. The seed is the only secret that is stored.
- The **public identity** (`PublicKey`) is 64 bytes: the X25519 public key followed by the Ed25519 public key. It is written as 128 lowercase hex characters. Every place that today holds a 64-hex `PublicKey` (contacts, relay and pickup keys, mailbox protocol keys, discovery requester keys, config, Android settings) now holds this 64-byte value.
- **Node ID** = `SHA-256("pathweft/node-id/v2\0" ‖ 64-byte public identity)`, still 32 bytes and 64 hex characters, so envelopes, routing tables, discovery and the mailbox keep their shapes.
- **Validity** when a public identity is parsed from outside: both halves non-zero; the Ed25519 half must be a valid curve point that is not of small order and lies in the prime-order subgroup (`crypto_core_ed25519_is_valid_point` checks all three); the X25519 half is any 32 bytes, and every Diffie-Hellman result is checked for the all-zero output as today. Anything else is rejected.
- **Use of the halves.** All current encryption (envelope `crypto_box`, sealed boxes, the mailbox's authenticated boxes, discovery requests) uses the X25519 half only. The Ed25519 half is used only by the new `sign` / `verify` functions, which always prefix a caller-supplied domain string (`domain ‖ 0x00 ‖ message`) so a signature made for one purpose cannot be reused for another.

## API (crates/pathweft-core, inside the existing unsafe boundary for libsodium calls)

- `Identity::generate()`, `Identity::from_seed([u8; 32])`, `identity.seed_bytes()` (replaces `from_secret` / `secret_bytes`), `identity.public_key() -> PublicKey`, `identity.id() -> NodeId`.
- `PublicKey::{enc_bytes(), sign_bytes(), node_id()}`, hex `Display` / `FromStr` (128 characters), serde as a hex string.
- `identity.sign(domain: &[u8], message: &[u8]) -> [u8; 64]`; `PublicKey::verify(domain, message, signature) -> bool`.
- Existing `box_to` / `box_from` / `seal` / `open` / `seal_anonymous` / `open_anonymous` keep their signatures and use the X25519 halves.

## Identity file

`{"version": 2, "seed": "<64 hex>"}`, same rules as today (mode 0600, private directory, created with `create_new`, never overwritten, size bound). A version 1 file (a bare X25519 secret) is **rejected with a clear message** ("this is an old single-key identity; create a new one with `pathweft identity new`"); it is never converted or overwritten, because converting would silently change the identity.

## Contact card v2 and verification code

- Card text: `pathweft:contact/2/<128 hex public identity>/<4 hex checksum>[/<name>]`. Checksum: first 2 bytes of `SHA-256("pathweft/contact-card/v2\0" ‖ 64-byte identity ‖ name)`. Maximum length 224 characters, checked before parsing. Same name rules and same strictness as v1. A `contact/1` card is rejected with the message "version 1 cards are no longer accepted; ask the person for a new card". A feed card (`pathweft:feed/1/...`) still never parses as a contact card, and the reverse.
- A QR code carries the card text; a 185-character card still fits a normal QR code (about version 9). Terminal and Android QR rendering and decoding keep working; the Android scanner accepts `pathweft:contact/2/` for contacts.
- **Verification code**: still 30 digits made of two 15-digit halves, one per key, shown in a fixed order, 5200 SHA-256 rounds each. Each half is now derived from the full 64-byte public identity with domain string `"pathweft/verification-code/v2\0"`, so verifying a code verifies **both** keys at once.

## Existing state on devices (what happens to old files)

Nothing is silently cleared, converted or overwritten.

- **Identity.** A version 1 identity file makes the node refuse to start with the error "old single-key identity". The Android app still opens in that case and shows a dialog: "This app was created with an older single-key identity, which cannot be used any more. Start fresh? Saved messages, contacts and app approvals tied to the old identity will be set aside, not deleted." On confirmation (a deliberate action) Pathweft **moves** the old identity file and all state bound to it into a dated subfolder (`old-identity-<date>`, mode 0700) and creates a new identity. The desktop equivalent is `pathweft identity archive-old --dir <state dir>` (plus the existing `identity new`). The owner may delete the folder later; nothing reads it.
- **State bound to the old node ID or holding old 64-hex keys.** The inbox, outbox, discovery counters, app approvals and the relay's mailbox registrations and stores already bind to their owner or hold keys. Each of them **refuses to open** with a clear message ("this file belongs to an older identity") and is never cleared by the node. The archive step above is the only thing that moves them.
- **Devices affected:** the Pixel 9a, the Moto g52 and the test emulators. The Pixel and Moto were wiped and reinstalled as fresh installs on 22 Nov 2026, and the emulators were reset; old app data was replaced, not migrated. Saved messages, contacts and approvals tied to the old identities went with them.

## Saved settings and configuration

- Every field that holds a public identity now requires the 128-hex form. A 64-hex value (an old key) is rejected with the message "public keys are now 128 hex characters (two keys); re-add this contact from a new card". Android settings that still list old contacts are rejected with that message until the owner removes them; there is no automatic migration.
- Feed keys (`FeedPublicKey`, Ed25519, their own seeds) are unchanged and independent of identities.

## Out of scope for this step

Signed membership logs and forwarded signed messages (still future, see [groups](groups.md)), and any change to the envelope format or to what the outbox, inbox or mailbox store. Forward secrecy ([forward-secrecy-spec](forward-secrecy-spec.md)) has since been built on this identity shape; signed group features remain future.

## Required tests

1. Key derivation known-answer: a fixed seed produces fixed X25519 and Ed25519 public keys and node ID (expected values computed independently with a reference script that follows this text and committed with the test); two different info strings give different keys; the signing key signs and verifies with domain separation; a signature for domain A fails under domain B; RFC 8032 vector still passes for the underlying Ed25519 wrapper.
2. Parsing: `PublicKey` rejects wrong length, uppercase, non-hex, zero halves, an invalid Ed25519 half and a small-order Ed25519 half; the 64-hex form gives the migration message.
3. Cards: v2 round trip, strictness cases from v1 retargeted (uppercase, typo, wrong checksum, changed name, dropped name, spaces, extra fields, zero key, too long), v1 card rejected with the specific message, feed card and contact card never parse as each other, checksum covers the full 64 bytes (changing only the Ed25519 half fails).
4. Verification code: symmetric, changes when either key half changes, different from v1 output for the same X25519 key.
5. Identity file: v2 round trip; v1 file rejected without being modified; permission and symlink checks as today.
6. Everything that worked still works: the full workspace tests, `scripts/discovery_demo.py`, `scripts/mailbox_demo.py`, `scripts/feed_demo.py`, `scripts/outbox_demo.py`, the Android bridge tests and the JVM tests, with fixtures updated mechanically; the Android UI tests run again on the emulator before the change is called done.
