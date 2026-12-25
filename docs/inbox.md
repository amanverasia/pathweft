# Saved incoming messages and receipt recovery

**What this is.** The shared Rust node saves authenticated incoming text, encrypted, before it shows it or sends a receipt. A sender whose receipt went missing can ask the recipient again, without resending the text. This complements the [outbox](outbox.md).

**Status, 22 Nov 2026.** Built in the shared Rust node, used by desktop and Android. Tested on desktop processes (Mac and Linux), and saved inboxes survive restarts on the phones. Open items: [PENDING](../PENDING.md). The file format history is in the [appendix](#appendix-file-format-versions).

## What happens when text arrives

1. The node checks the envelope is addressed to it, from a pinned contact, and decrypts and authenticates it.
2. It saves the **encrypted envelope** and the sender's public key in the inbox, privately and atomically, before anything else.
3. Only then does it show the text (`text_received`) and send a receipt.

| Case | Shown? | Receipt sent? |
|---|---|---|
| New message | yes, once | yes |
| Same message again (even with a changed hop budget) | no | yes (so a sender who lost the first receipt can still be confirmed) |
| Message the owner has forgotten | no | no |
| Authentication fails, or the payload is not text | no; nothing is stored | no |

If saving fails, the node does not show the text or send a receipt, and stops accepting further inbox changes until restart.

## Asking for a lost receipt

A saved outgoing message becomes `unconfirmed` when it may have been sent but no receipt arrived within ten seconds, or after a restart during sending. The outbox then sends a **receipt request**: a new encrypted payload `{"kind":"receipt_request","message_id":"..."}` in a fresh envelope with its own ID, so relays' duplicate filters do not block it. It carries only the original message ID, never the text.

The recipient answers with a normal receipt only if its inbox still holds that message **from that same authenticated requester**. Otherwise it records `receipt_requested` with `known: false` and stays silent. A matching authenticated receipt moves the outbox entry to `delivered`.

If the first query attempt does not confirm delivery, later recovery attempts use **redelivery**. The sender places the unchanged encrypted original in a fresh encrypted outer envelope with a new ID, allowing relays to forward it instead of dropping it as a duplicate. The recipient verifies that inner and outer endpoints match, authenticates the inner text, and applies the same save/deduplicate rules above. New text is saved and shown once; duplicate text only gets another receipt; forgotten text gets neither. Query and redelivery attempts share the 1, 2, 4, 8, 16 and then 30-second backoff schedule, stopping at a saved receipt or the original lifetime's expiry.

## Commands

```sh
target/debug/pathweft inbox --socket .pathweft-state/c.sock list
target/debug/pathweft inbox --socket .pathweft-state/c.sock read --message-id MESSAGE_UUID
target/debug/pathweft inbox --socket .pathweft-state/c.sock forget --message-id MESSAGE_UUID
```

The local JSON requests are `{"command":"inbox"}`, `{"command":"inbox_read","message_id":"..."}` and `{"command":"inbox_forget","message_id":"..."}`. `list` returns metadata; `read` decrypts one message for the local owner.

A message is the pair (sender, message ID), so two contacts may use the same ID (see [version 6](#one-id-from-two-senders-version-6-optional)). Then `read` and `forget` by ID alone refuse with "two senders used this message id; name the sender (source)". Name the sender with `--source NODE_ID` on the CLI, or `"source":"..."` in the JSON request; the listing shows each message's `source`. Callers should send `source` only when the listing holds that ID twice: a node from before 23 November 2026 refuses the unknown field. These are development interfaces, not the final app API. Android's **Saved incoming** dialog lists retained metadata on demand, decrypts a selected message for display, and asks for confirmation before forgetting it. Forgetting warns that future receipts stop.

## Storage and limits

- For a control socket `c.sock`, the inbox is `c.sock.inbox.json` beside it: mode 0600 in a private directory, owner-bound and versioned, written with the same private temporary file, sync and atomic rename as the outbox. Malformed, oversized, foreign-owner, symlink and overly permissive files are rejected without clearing them.
- At most 64 stored messages and 2 MiB. A host with a [history](#history-of-personal-messages-e-49), such as the Android app, moves the person's older messages out of the way; without one a full inbox refuses new messages. Since 4 Dec 2026 each app channel holds at most 16 messages and 512 KiB, all apps together at most 48 messages and 768 KiB, and app messages expire after 7 days ([app shares and expiry](app-interface.md#app-shares-and-expiry-e-15)). Forgetting a message keeps a small marker (up to 1024) so an immediate replay is not shown again; the oldest markers are eventually dropped, so this is bounded protection, not permanent replay protection.
- The inbox stores ciphertext, not plain text, but the node's private key is on the same machine: anyone with the owner's OS account can read both.
- Receipt requests are encrypted between the two endpoints; relays see only routing metadata, as with all traffic.
- Relays still do not store transit packets. Redelivery can recover text lost before the recipient or a lost receipt, but only while the sender's original lifetime lasts and a currently configured route works. Forgetting a recipient inbox entry deliberately stops its receipts, so a sender can remain `unconfirmed` even though text previously arrived. Bounded retention and duplicate suppression are not exactly-once delivery. Filesystem sync is used, but actual power-loss behaviour has not been tested.
- **Honest limit (saved decrypted text).** the key is derived from the identity seed, which sits in the identity file on the same device. Someone who steals an unlocked phone, or the phone and its identity seed, can read the saved messages. At-rest encryption protects the file from being read without the seed (a copied inbox file, a backup without the identity); it does not protect against a thief who also has the seed.

## History of personal messages (E-49)

Built on 15 December 2026. The Android app uses it (`Node::start_with_history`). On the desktop nothing changes: every message stays in `inbox` and `outbox` until you forget it.

**Why.** The Android chat shows the saved inbox and [outbox](outbox.md). Each holds 64 entries for all contacts together, and nothing removed the person's own ones. After 64 sent messages the node answered "outbox full", and after 64 received ones it refused new messages. Group updates and new secure sessions also need free places in the outbox.

**What happens now.** When the person's own messages take half of the inbox, or the inbox is full, the older half of them moves to the history. In the outbox, finished messages (delivered, expired, cancelled, or never confirmed within their lifetime) move when 16 of them are there; the newest 8 stay. Messages of apps never move.

- **Files.** One file per contact: `c.sock.inbox-history/<node ID>.json` for received messages and `c.sock.outbox-history/<node ID>.json` for sent ones. They are private, bound to the owner and written like the inbox. Every text is sealed with the at-rest key.
- **Size.** The newest 256 messages per contact and direction, at most 2 MiB per file. Older ones are deleted. The inbox keeps a marker for a deleted one, as after a forget.
- **Still a received message.** A repeat of an older message is a duplicate, and its receipt can still be asked for. The history keeps the message ID, the content hash, the ratchet labels and the stored receipt for this. The envelope itself is dropped.
- **Still a sent message.** A receipt that comes late, when the lifetime of its message is over, still turns `unconfirmed` into `delivered` in the history.
- **Crashes.** The history is saved before the inbox or outbox lets go of a message. After a crash in between, the node finds the message in both places at the next start and keeps the one in the inbox or outbox. The marker for a message that no longer fits is saved before the history drops it.
- **Full disk.** If the history cannot be saved, messages stay where they are. New ones are refused only when the 64 places are used up.
- **Older programs.** The inbox and outbox file formats did not change. An older app version does not show the messages in the history, and it leaves those files alone.
- **Deleting.** `inbox_forget` and `forget` also find older messages. **Delete chat** in the app (`Node::forget_personal_messages`) removes every personal message to and from one contact, here and in the history, also those that still wait to be sent. One that is being written at that moment can still arrive. The node first saves which messages go, in `c.sock.chat-deletion.json`. If it stops in the middle, or a file cannot be saved, the next start deletes the rest. Messages that came later stay.
- **Start-up.** A history file that is damaged or belongs to another identity stops the node from starting, like a damaged inbox.

## Tests and evidence

Unit tests cover the unconfirmed flag (saving, listing, reading, an app seeing it only for its own contacts, loading older versions, refusing the field below version 7 and above 7, the version falling back when the last flagged message is forgotten, and a repeat never changing it), a restart text staying flagged after the node restarts and after promotion, encrypted persistence across restart, duplicates with changed hop budgets, authentication and non-text rejection, private ownership and I/O failures blocking acknowledgement, capacity and forgotten-message markers, and recovery scheduling. Redelivery tests add maximum-size text, unchanged inner identity and ciphertext, matching endpoints, non-text rejection and a late receipt preventing redelivery.

Process proofs (17-18 Nov): the eight-check [Mac](../work/inbox-receipt-process-mac.json) and [Linux](../work/inbox-receipt-process-linux.json) reports (initial inbox and receipt-query milestone), and the nine-check [Mac process proof](../work/redelivery-process-mac.json), which adds:

- **Text never arrived:** after a crash right after writing, a receipt-query attempt is followed by redelivery through the relay. The recipient saves and shows the text once, and the original outbox entry becomes `delivered`.
- **Receipt lost and text already saved:** the recipient is force-killed and kept down through the first query, then restarted. Redelivery matches its durable inbox and produces a receipt without showing the text twice. The relay never sees the plaintext.
- **Receipt query succeeds later:** an authenticated answer from the restarted recipient's saved inbox confirms delivery; a real-socket regression separately proves that such an answer can arrive before any redelivery.

Saved inboxes survive restarts on the phones too (see [CONTEXT](../CONTEXT.md)). Power-loss behaviour has not been tested. Run locally with:

```sh
cargo build --locked -p pathweft
python3 scripts/outbox_demo.py --binary target/debug/pathweft
```

## Appendix: file format versions

The inbox file is version 1 while no entry needs more. The versions below are written only while a record needs them, and older versions still load.

### Entries that carry their payload (version 2, optional)

An inbox entry may carry `inner`: the decrypted payload JSON sealed with a storage key derived from the identity seed (HKDF-SHA256, info `pathweft/at-rest/v1`; XChaCha20-Poly1305 with a fresh random nonce, stored as `0x01 || nonce || ciphertext || tag`, written as base64). The associated data is the store kind (`inbox`) and the message ID, so a blob cannot be moved to another record or between the inbox and the outbox. For such an entry the saved envelope only identifies and deduplicates the message; `read` and the channel come from `inner`, so the message stays readable when the envelope can no longer be decrypted (the forward-secrecy design deletes those keys: [forward-secrecy spec](forward-secrecy-spec.md#saved-messages-inbox-and-outbox)). A `Secure` text (forward secrecy on, slice 3a part 2) is saved this way: the envelope only identifies and deduplicates it, the decrypted text is the sealed `inner`. Plain text is still saved as the encrypted envelope.

The file is version 1 while no entry has `inner` and becomes version 2 only while one exists, so a node that never uses the new kind keeps writing files older programs can read; forgetting the last such entry returns the file to version 1. A version 1 file with an `inner` field, an unknown version, a malformed or oversized blob (41 to 4137 bytes), a modified blob or a blob sealed by another identity is rejected when the file loads, without clearing it. The `inner` field counts toward the 2 MiB file limit and the 64-entry limit: 64 entries with a 512-control-character inner payload take about 1.1 MB.

### Ratchet labels and `plain_after_secure` (version 3, optional)

A saved `Secure` message also carries its ratchet **label** `{ratchet_pub, n}` (the sender's ratchet public key and message number), saved in the same write as the message; forgetting the message keeps the label in the marker. The node asks the inbox (`Inbox::has_label(contact, label)`) whether a label is known: a known label whose message no longer decrypts is a duplicate (the receipt is answered again if the message is still held, since slice 3b with the stored `Secure` receipt unchanged, see below; nothing is stored or changed), and a known label whose message still decrypts means an earlier receive was interrupted after the inbox write (the message is not stored twice, the session is committed, and the message is shown and receipted unless the owner forgot it meanwhile). A plain text that arrives after a `Secure` message from the same contact was accepted is stored and receipted as always but carries `"plain_after_secure": true` in its record, in the `inbox` listing and in its app event (counter and event `plain_after_secure`); an older plain outbox entry of the peer can legitimately arrive late, so it is flagged, not dropped.

The file is version 1 while no entry has `inner`, 2 while one does, and **3 only while a label or the flag exists** (a record with a label always has `inner`); forgetting the last one returns it to 2 or 1. Versions 1 and 2 files load unchanged; a label or flag in a version 1 or 2 file, a label without `inner` and unknown versions are refused when the file loads.

### Stored receipts (version 4, optional)

A saved `Secure` message may also carry `receipt`: the exact sealed envelope of the `Secure` receipt the node minted for it (slice 3b), stored in the same atomic write as the rest of the file BEFORE the receipt is first sent. At most one per message (the first stored wins), only on a message that has a label, and it must be an envelope from the owner to the message's sender (any other record is refused when the file loads). A duplicate of the message (the same envelope, a changed hop budget, a `Redelivery` wrapper, a mailbox pickup copy, a plain or `Secure` receipt request) is answered with these bytes unchanged inside a `redelivery` wrapper, so the ratchet never takes another step for the same message; a message with no stored bytes (a crash before the store) is given one receipt, minted once, at the next duplicate; a plain message and a Hello keep the ordinary plain receipt; a forgotten message is not answered and its stored bytes go with it (the marker keeps only the label). About 2.1 KB of JSON per receipt (measured, [sessions](sessions.md#slice-3b-secure-receipts-unsent-send-rollback-late-race-loser)): 64 saved messages add about 130 KB to a file whose limit is 2 MiB. A receipt or receipt request that arrives is never saved in the inbox (a receipt confirms an outbox entry, a request is only answered).

The file is version 4 only while a stored receipt exists (it also holds labels and sealed `inner` payloads); forgetting the last returns it to 3, 2 or 1. Versions 1 to 3 load unchanged; a `receipt` in an older version, on a message without a label or with wrong endpoints, and unknown versions are refused when the file loads.

### Message ids and further labels (version 5, optional)

Forward secrecy, slice 4a part 1. A `Secure` text is identified by its INNER id (the id inside the ratchet message), not by the id of the envelope that carried it, because a re-encryption of the same message travels under a new envelope id. A record whose inner id differs from its envelope's id carries `message_id`; an absent `message_id` means "the same as `packet.id`" (every record before this slice, and every message the node creates today). The listing (`message_id`), `read`, `forget`, the forgotten marker, `retained_from`, the receipt slot and the receipt all use that id; the sealed `inner` blob is bound to it (its associated data names the inner id, which equals the envelope id for every older record).

**Duplicates of an inner-sealed record compare the source and the inner id only**, never the envelope's content hash: the original and a re-encryption are different ciphertexts in different envelopes and are still one message. The second delivery stores nothing new except that its ratchet label is remembered next to the record (`more_labels`, at most 8, oldest dropped, saved in one atomic write), so that a repeat of that ciphertext (a redelivery wrapper around it, a mailbox copy) is also recognised as a duplicate and answered with the stored receipt: `Inbox::message_for_label(contact, label)` returns the retained message's id for any of its labels. The same applies to a forgotten marker (`more_labels` there too). The same inner id from another source is another message (since S-21, see version 6). A plain record keeps today's rule (the content hash of the envelope; a changed hop budget is still a duplicate). A message must not have a nil inner id.

The file is version 5 only while a record has `message_id` or `more_labels` (it then also holds everything older versions hold); forgetting the last one returns it to 4, 3, 2 or 1. Versions 1 to 4 load unchanged; `message_id` or `more_labels` in an older version, a `message_id` that is nil or equal to the envelope id, on a record without `inner`, two records with one sender and id, more than 8 further labels, and unknown versions are refused when the file loads.

### One id from two senders (version 6, optional)

Security review E-1 (PENDING S-21, fixed 23 November 2026). Before this, message ids were unique across all contacts. A contact who saw another contact's message id in transit (a forwarding relay sees envelope ids, and a first `Secure` send uses the envelope id as its inner id) could deliver its own message under that id first, and the genuine message was then refused on every delivery, redelivery and re-encryption. Now every rule names the sender and the id together: duplicates, forgotten markers, the load check, receipts and labels. Another sender's record or marker with the same id never blocks a message.

- `read` and `forget` look only inside the caller's scope (the owner's channel, or an app's channel and granted contacts). One match is used; two need the sender named (`source`); a `source` outside the scope is "unknown retained message", so an app learns nothing about contacts outside its grant.
- The file is version 6 only while two records (retained or forgotten) share an id; it then holds everything older versions hold. Two records with one id in an older version are refused when the file loads, so an older program fails with a clear version error instead of misreading the file.
- **Limit (at rest):** the sealed `inner` blob is bound to the store kind and the message id, not to the sender. Someone who can write the inbox file could swap the blobs of two records that share an id. That needs write access to the owner's private file, which already gives far more.
- **Android markers:** until 4 December 2026 the phone app kept its own "unconfirmed restart" marker by message id, so a marker on either of two messages with one id showed on both. Since [version 7](#the-unconfirmed-flag-version-7-optional) the flag is in each record, so each message shows only its own.
- **Limit (relays):** a forwarding relay's duplicate filter (`Router`, in memory, 1024 ids) still drops a second envelope with an id it has already forwarded. That affects one copy on one relay; redelivery wrappers and mailbox copies carry fresh ids.

### The unconfirmed flag (version 7, optional)

PENDING E-1 (4 December 2026). With forward secrecy on, a contact can start a new secure session after it lost its data or reinstalled. Our node first holds that session as **pending**: it cannot yet tell the real contact from someone replaying an old recorded start. The node still delivers the text that came with it, and marks it `unconfirmed` ([forward-secrecy spec, section 10](forward-secrecy-spec.md#10-delivering-from-a-pending-record-replay-of-old-texts-advisor-point-6)). The line is neutral, not a warning: nothing is proven yet.

Until this version the mark existed only in the live `text_received` and `app_text_received` events, so a program that missed the event, or whose process was killed, lost it. Now the node saves it with the record.

- **The field.** A record may carry `"unconfirmed": true`. A record without the field means "not unconfirmed". The field is never written as `false`.
- **Written once.** The flag is set when the message is first saved and never changed afterwards. Promoting the pending session does not clear it, because it records how the message arrived. A repeat of the same message (a second copy, a re-encryption, a redelivery) never sets or clears it. Forgetting the message removes the flag with it; the forgotten marker does not keep it.
- **Listings and reads.** The owner's and an app's `inbox` listing and `inbox_read` return `"unconfirmed": true` on such a message, and nothing when it is not set (as with `plain_after_secure`). An app sees the field only on messages it may already see: its own channel and its approved contacts. The command-line `pathweft inbox list` and `read` print the node's reply unchanged, so they show it too.
- **The file version.** The file is version 7 only while a flagged record exists, and then also holds everything older versions hold. Forgetting the last flagged message returns the file to version 6 or lower, so a node that never needs the flag keeps writing files older programs can read. Versions 1 to 6 load unchanged. The field in a file below version 7, and any version above 7, are refused when the file loads, without clearing it.
- **Size.** The field adds about 20 bytes to a record. With all 64 places flagged that is about 1.3 KB, so the 64-message and 2 MiB limits did not change.
- **Limit (older messages).** The flag says how the message arrived, not that anything is wrong with it. A message that arrived before this version was saved without the field, so it shows no line even if it arrived unconfirmed (forward secrecy is off on Android, so no phone holds such messages).

### Replacing a stored receipt (slice 4a part 2)

A stored receipt is sealed under a ratchet key of the receiver's session at the time. When that session is gone (a lost session) the sender cannot read the bytes, so the node treats them as absent (their header's ratchet key is in no current session record's sending keys) and `Inbox::replace_receipt` overwrites them with a freshly minted receipt on the current session (same atomic write rules as `store_receipt`; with no session at all the answer is the plain receipt and the old bytes stay until a session exists). A re-encrypted copy of a message the inbox already holds is a duplicate by inner id (source and inner id only, never the envelope content hash) and is answered the same way.
