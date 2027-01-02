//! Measured size bounds for every place an envelope travels or rests (forward-secrecy node
//! integration, slice 1). Every number asserted here is measured from real sealed objects or from
//! synthetic envelopes whose ciphertext is all `255` (three decimal digits plus a comma, the
//! worst case for the JSON number-array encoding of `Envelope.ciphertext`).
//!
//! Summary (see docs/protocol.md, "Size bounds"): a ciphertext of C bytes costs `4C + 3` bytes of
//! JSON at worst (about `3.57C` for real ciphertext) plus a fixed envelope overhead. The stages
//! carry different largest originals; `MAX_PLAINTEXT_BYTES = 8192` is reachable only by a
//! `Redelivery` wrapper (the end of the chain), never by an original that is wrapped again.
use crate::{
    inbox::{Acceptance, Inbox},
    mailbox::{Deposit, MailboxRelay},
    outbox::Outbox,
    storage, wire,
};
use pathweft_core::{
    AppChannel, DEFAULT_HOPS, Envelope, Error, Identity, MAX_CIPHERTEXT_BYTES, MAX_PLAINTEXT_BYTES,
    MAX_TEXT_BYTES, Payload, VERSION, discovery::MAX_SEALED_HOP_BYTES,
};
use serde_json::json;
use std::{fs, path::PathBuf};
use uuid::Uuid;

/// Plaintext bound before the 8192 raise.
const OLD_MAX_PLAINTEXT: usize = 4096;
/// Sealed mailbox copy bound (`mailbox::MAX_SEALED_BYTES`, unchanged).
const SEALED_COPY_BYTES: usize = 16 * 1024;
/// A discovery hop is `HOP_PURPOSE` (15 bytes) plus the envelope JSON inside a sealed box (48).
const HOP_ENVELOPE_JSON_BYTES: usize = MAX_SEALED_HOP_BYTES - 48 - 15;

struct Directory(PathBuf);
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn directory() -> Directory {
    let directory = Directory(std::env::temp_dir().join(format!("pw-sizes-{}", Uuid::new_v4())));
    storage::private_directory(&directory.0).unwrap();
    directory
}

fn synthetic(source: &Identity, destination: &Identity, ciphertext: usize) -> Envelope {
    Envelope {
        version: VERSION,
        id: Uuid::new_v4(),
        source: source.id(),
        destination: destination.id(),
        remaining_hops: DEFAULT_HOPS,
        nonce: [255; 24],
        ciphertext: vec![255; ciphertext],
    }
}

fn json_len(envelope: &Envelope) -> usize {
    serde_json::to_vec(envelope).unwrap().len()
}

fn relay() -> MailboxRelay {
    MailboxRelay {
        address: Some("127.0.0.1:4501".parse().unwrap()),
        public_key: Identity::generate().unwrap().public_key(),
    }
}

/// Largest `n` in `lo..=hi` for which `fits(n)` holds (`hi` if all fit), given that `fits` is
/// monotone.
fn crossover(lo: usize, hi: usize, fits: impl Fn(usize) -> bool) -> usize {
    assert!(fits(lo));
    let (mut lo, mut hi) = (lo, hi);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

fn channel() -> AppChannel {
    // Exactly MAX_CHANNEL_BYTES (64) bytes.
    format!("org.{}", "x".repeat(60)).parse().unwrap()
}

fn ascii_text() -> Payload {
    Payload::AppText {
        sent_at_ms: 0,
        channel: channel(),
        text: "a".repeat(MAX_TEXT_BYTES),
    }
}

fn control_text() -> Payload {
    Payload::AppText {
        sent_at_ms: 0,
        channel: channel(),
        text: "\u{1}".repeat(MAX_TEXT_BYTES),
    }
}

/// Inbox filler `index` of 64: the first 48 are control texts for three 64-byte app channels
/// (16 each, the most apps may hold), the last 16 the person's own control texts (E-15).
fn control_for(index: usize) -> Payload {
    let text = "\u{1}".repeat(MAX_TEXT_BYTES);
    if index < 48 {
        Payload::AppText {
            sent_at_ms: 0,
            channel: format!("org.{}{}", "x".repeat(59), index / 16)
                .parse()
                .unwrap(),
            text,
        }
    } else {
        Payload::Text {
            sent_at_ms: 0,
            reply: None,
            text,
        }
    }
}

/// The largest `Redelivery` wrapper that `Identity::seal` accepts, for an original whose
/// ciphertext is `n` bytes of `255`, and the plaintext bound it meets.
fn redelivery_fits(a: &Identity, b: &Identity, n: usize) -> bool {
    match a.seal(
        b.public_key(),
        Payload::Redelivery {
            packet: synthetic(a, b, n),
        },
    ) {
        Ok(_) => true,
        Err(Error::InvalidText) => false,
        Err(other) => panic!("unexpected {other:?}"),
    }
}

#[test]
fn bounds_are_consistent_and_the_old_maximum_still_works() {
    assert_eq!(MAX_PLAINTEXT_BYTES, 8192);
    assert_eq!(MAX_CIPHERTEXT_BYTES, 8208);
    let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    // A wrapper whose plaintext sits at the OLD 4096 bound (within one 4-byte step) still seals,
    // opens, and fits a direct frame, an old-style hop and a sealed mailbox copy limit as before.
    let old_n = crossover(16, 3000, |n| {
        let wrapper = serde_json::to_vec(&Payload::Redelivery {
            packet: synthetic(&a, &b, n),
        })
        .unwrap();
        // Payload JSON plus the protected-content fields around it (measured below) <= 4096.
        wrapper.len() + 258 <= OLD_MAX_PLAINTEXT
    });
    let wrapped = a
        .seal(
            b.public_key(),
            Payload::Redelivery {
                packet: synthetic(&a, &b, old_n),
            },
        )
        .unwrap();
    let plaintext = wrapped.ciphertext.len() - 16;
    eprintln!("old-max wrapper: original ciphertext {old_n}, plaintext {plaintext}");
    assert!(
        (OLD_MAX_PLAINTEXT - 8..=OLD_MAX_PLAINTEXT).contains(&plaintext),
        "{plaintext}"
    );
    assert!(b.open(a.public_key(), &wrapped).is_ok());
    assert!(json_len(&wrapped) <= wire::MAX_FRAME_BYTES);
}

#[test]
fn eight_k_plaintext_exists_only_as_a_redelivery_wrapper_and_only_on_direct_frames() {
    let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    // Text and app text cannot get near 8192: even 512 control bytes (JSON \u0001, six bytes each)
    // give about 3.4 KB of plaintext.
    let control = a.seal(b.public_key(), control_text()).unwrap();
    let control_plain = control.ciphertext.len() - 16;
    eprintln!("512-control-byte app text: plaintext {control_plain}");
    assert!((3000..4096).contains(&control_plain), "{control_plain}");

    // The largest redeliverable original (ciphertext of worst-case digits) for plaintext 8192.
    let worst_n = crossover(16, 3000, |n| redelivery_fits(&a, &b, n));
    let wrapper = a
        .seal(
            b.public_key(),
            Payload::Redelivery {
                packet: synthetic(&a, &b, worst_n),
            },
        )
        .unwrap();
    let plaintext = wrapper.ciphertext.len() - 16;
    eprintln!(
        "8192 wrapper: original ciphertext {worst_n}, plaintext {plaintext}, ciphertext {}",
        wrapper.ciphertext.len()
    );
    assert!((MAX_PLAINTEXT_BYTES - 8..=MAX_PLAINTEXT_BYTES).contains(&plaintext));
    assert!(wrapper.ciphertext.len() <= MAX_CIPHERTEXT_BYTES);
    assert!(b.open(a.public_key(), &wrapper).is_ok());
    assert!(!redelivery_fits(&a, &b, worst_n + 1));
    // The original that the wrapper carries is itself an envelope of this size: real ciphertext
    // averages 3.57 bytes of JSON per byte, so about 8208 * 3.57 = 29.3 KB for the wrapper.
    let wrapper_json = json_len(&wrapper);
    eprintln!("8192 wrapper real JSON {wrapper_json}");
    assert!(wrapper_json <= wire::MAX_FRAME_BYTES, "{wrapper_json}");
    // Worst case: every ciphertext byte three digits wide. An 8208-byte ciphertext then needs
    // more than a 32 KiB frame, and `wire::write_bytes` refuses it instead of corrupting it.
    let worst = synthetic(&a, &b, MAX_CIPHERTEXT_BYTES);
    let worst_json = json_len(&worst);
    eprintln!("8208-byte all-255 envelope JSON {worst_json}");
    assert!(worst_json > wire::MAX_FRAME_BYTES);
    let crossover_frame = crossover(16, 8208, |n| {
        json_len(&synthetic(&a, &b, n)) <= wire::MAX_FRAME_BYTES
    });
    eprintln!("direct frame crossover (all-255 ciphertext) {crossover_frame}");
    assert_eq!(crossover_frame, 8103);
    // A discovery hop carries the envelope JSON in a 24,000-byte sealed box: a real 8208-byte
    // ciphertext does not fit, so a wrapper at the bound travels only over direct connections.
    let hop_worst = crossover(16, 8208, |n| {
        json_len(&synthetic(&a, &b, n)) <= HOP_ENVELOPE_JSON_BYTES
    });
    eprintln!(
        "discovery hop crossover (all-255) {hop_worst}, real JSON limit {HOP_ENVELOPE_JSON_BYTES}"
    );
    assert!(wrapper_json > HOP_ENVELOPE_JSON_BYTES);
    assert_eq!(hop_worst, 5_895);
}

#[test]
fn maximum_text_survives_outbox_mailbox_redelivery_and_inbox() {
    let owner = Identity::generate().unwrap();
    let peer = Identity::generate().unwrap();
    let plain_text = Payload::Text {
        sent_at_ms: 0,
        reply: None,
        text: "a".repeat(MAX_TEXT_BYTES),
    };
    for (name, payload) in [("ascii app text", ascii_text()), ("ascii text", plain_text)] {
        let original = owner.seal(peer.public_key(), payload.clone()).unwrap();
        let original_json = json_len(&original);
        eprintln!(
            "{name}: original ciphertext {} json {original_json}",
            original.ciphertext.len()
        );

        // Outbox record, with and without the sealed mailbox copy.
        let dir = directory();
        let mut outbox = Outbox::open(dir.0.join("outbox.json"), owner.id(), 1000).unwrap();
        let deposit = Deposit::new(relay(), Uuid::new_v4(), peer.public_key(), &original).unwrap();
        let sealed = deposit.copy.sealed.len();
        eprintln!("{name}: sealed copy {sealed} (bound {SEALED_COPY_BYTES})");
        assert!(sealed <= SEALED_COPY_BYTES);
        let opened = deposit.copy.open(&peer, deposit.label, 1, 1).unwrap();
        outbox
            .enqueue_mailbox(original.clone(), 60_000, 1000, deposit)
            .unwrap();
        assert_eq!(
            peer.open(owner.public_key(), &opened).unwrap(),
            payload.clone()
        );

        // Redelivery wrapper around the unchanged original: seals, opens, fits a frame and a hop.
        let wrapper = owner
            .seal(
                peer.public_key(),
                Payload::Redelivery {
                    packet: original.clone(),
                },
            )
            .unwrap();
        let wrapper_json = json_len(&wrapper);
        eprintln!(
            "{name}: wrapper plaintext {} ciphertext {} json {wrapper_json}",
            wrapper.ciphertext.len() - 16,
            wrapper.ciphertext.len()
        );
        assert!(wrapper_json <= wire::MAX_FRAME_BYTES);
        assert!(wrapper_json <= HOP_ENVELOPE_JSON_BYTES);
        let Payload::Redelivery { packet } = peer.open(owner.public_key(), &wrapper).unwrap()
        else {
            panic!("not a redelivery");
        };
        assert_eq!(packet, original);

        // Inbox save of the carried original.
        let inbox_dir = directory();
        let mut inbox = Inbox::open(inbox_dir.0.join("inbox.json"), &peer).unwrap();
        assert!(matches!(
            inbox
                .accept(&peer, owner.public_key(), &packet, 1000)
                .unwrap(),
            Acceptance::New { .. }
        ));
    }
}

/// Pseudo-random bytes (SHA-256 in counter mode, fixed seed): the decimal width distribution of
/// real AEAD ciphertext, but reproducible.
fn typical(n: usize) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let mut out = Vec::with_capacity(n + 32);
    let mut counter = 0_u32;
    while out.len() < n {
        out.extend_from_slice(&Sha256::digest(
            [b"size-bounds".as_slice(), &counter.to_be_bytes()].concat(),
        ));
        counter += 1;
    }
    out.truncate(n);
    out
}

fn worst(n: usize) -> Vec<u8> {
    vec![255; n]
}

fn envelope_with(a: &Identity, b: &Identity, ciphertext: Vec<u8>) -> Envelope {
    Envelope {
        ciphertext,
        ..synthetic(a, b, 16)
    }
}

/// Every stage's largest original ciphertext, for worst-case (all `255`) and typical
/// (uniformly random) ciphertext bytes. The values are measured, not computed from a formula.
#[test]
fn stage_crossovers_are_pinned() {
    let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let mut rows = Vec::new();
    for (name, fill) in [
        ("worst", worst as fn(usize) -> Vec<u8>),
        ("typical", typical),
    ] {
        let frame = crossover(16, 8208, |n| {
            json_len(&envelope_with(&a, &b, fill(n))) <= wire::MAX_FRAME_BYTES
        });
        let hop = crossover(16, 8208, |n| {
            json_len(&envelope_with(&a, &b, fill(n))) <= HOP_ENVELOPE_JSON_BYTES
        });
        let mailbox = crossover(16, 8208, |n| {
            Deposit::new(
                relay(),
                Uuid::new_v4(),
                b.public_key(),
                &envelope_with(&a, &b, fill(n)),
            )
            .is_ok()
        });
        let wrapper = crossover(16, 3000, |n| {
            a.seal(
                b.public_key(),
                Payload::Redelivery {
                    packet: envelope_with(&a, &b, fill(n)),
                },
            )
            .is_ok()
        });
        rows.push((name, frame, hop, mailbox, wrapper));
    }
    assert_eq!(
        rows,
        [
            ("worst", 8103, 5895, 3968, 1888),
            ("typical", 8208, 6624, 4458, 2125)
        ]
    );
}

/// 512 control bytes are the largest ordinary text (JSON `\u0001`, six bytes each).
#[test]
fn control_character_text_fits_mailbox_and_inbox_but_not_a_redelivery_wrapper() {
    let (owner, peer) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let original = owner.seal(peer.public_key(), control_text()).unwrap();
    let original_json = json_len(&original);
    let deposit = Deposit::new(relay(), Uuid::new_v4(), peer.public_key(), &original).unwrap();
    eprintln!(
        "control text: plaintext {}, envelope json {original_json}, sealed copy {}",
        original.ciphertext.len() - 16,
        deposit.copy.sealed.len()
    );
    assert!(deposit.copy.sealed.len() <= SEALED_COPY_BYTES);
    assert!(original_json <= HOP_ENVELOPE_JSON_BYTES);
    let dir = directory();
    let mut inbox = Inbox::open(dir.0.join("inbox.json"), &peer).unwrap();
    assert!(matches!(
        inbox
            .accept(&peer, owner.public_key(), &original, 1000)
            .unwrap(),
        Acceptance::New { .. }
    ));
    // Pre-existing limit, unchanged by the raise to 8192: the wrapper would need about
    // `original_json` plus 300 bytes of plaintext, and 8192 is far below that.
    assert!(original_json + 300 > MAX_PLAINTEXT_BYTES);
    assert!(matches!(
        owner.seal(peer.public_key(), Payload::Redelivery { packet: original }),
        Err(Error::InvalidText)
    ));
}

/// How many maximum-size entries fit each store, measured by filling it.
#[test]
fn file_limits_for_maximum_size_entries() {
    let (owner, peer) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let secure_sized = envelope_with(&owner, &peer, worst(1_246));
    let mut rows = Vec::new();
    for (name, packet, mailbox) in [
        (
            "ascii text",
            owner.seal(peer.public_key(), ascii_text()).unwrap(),
            false,
        ),
        (
            "ascii text + mailbox copy",
            owner.seal(peer.public_key(), ascii_text()).unwrap(),
            true,
        ),
        (
            "control text + mailbox copy",
            owner.seal(peer.public_key(), control_text()).unwrap(),
            true,
        ),
        ("1246-byte ciphertext + mailbox copy", secure_sized, true),
    ] {
        let dir = directory();
        let path = dir.0.join("outbox.json");
        let mut outbox = Outbox::open(path.clone(), owner.id(), 1000).unwrap();
        let mut stored = 0;
        for _ in 0..crate::outbox::CAPACITY {
            let mut packet = packet.clone();
            packet.id = Uuid::new_v4();
            let result = if mailbox {
                let deposit =
                    Deposit::new(relay(), Uuid::new_v4(), peer.public_key(), &packet).unwrap();
                outbox.enqueue_mailbox(packet, 60_000, 1000, deposit)
            } else {
                outbox.enqueue(packet, 60_000, 1000)
            };
            if result.is_err() {
                break;
            }
            stored += 1;
        }
        let bytes = fs::metadata(&path).unwrap().len();
        eprintln!("outbox {name}: {stored} entries, file {bytes} bytes");
        rows.push((name, stored, bytes));
    }
    // Entries stop at the 1 MiB file limit (raised from 512 KiB in forward-secrecy slice 3a; a
    // graceful "outbox exceeds size limit" refusal, never a corrupt file). Ranges allow for the
    // random digits of real ciphertext. With a mailbox copy each, ASCII text and a first-flight
    // sized ciphertext now fill all 64 slots; only escape-heavy text still hits the file limit.
    let counts: Vec<_> = rows.iter().map(|(_, stored, _)| *stored).collect();
    assert_eq!(counts[0], 64);
    assert_eq!(counts[1], 64, "{counts:?}");
    assert!((33..=35).contains(&counts[2]), "{counts:?}");
    assert_eq!(counts[3], 64, "{counts:?}");
    assert!(rows.iter().all(|(_, _, bytes)| *bytes <= 1024 * 1024));
}

/// Inbox rows, and the outbox rows once entries also carry the sealed `inner` payload.
#[test]
fn file_limits_with_and_without_inner() {
    let (owner, peer) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    // Inbox: the owner of the file is `peer`, the sender `owner`.
    let mut inbox_rows = Vec::new();
    for (name, packet, inner) in [
        (
            "control text, envelope only",
            owner.seal(peer.public_key(), control_text()).unwrap(),
            None,
        ),
        (
            "control text, envelope + inner",
            owner.seal(peer.public_key(), control_text()).unwrap(),
            Some(control_text()),
        ),
        (
            "1246-byte ciphertext + control inner",
            envelope_with(&owner, &peer, worst(1_246)),
            Some(control_text()),
        ),
        (
            "8208-byte ciphertext + control inner",
            envelope_with(&owner, &peer, worst(MAX_CIPHERTEXT_BYTES)),
            Some(control_text()),
        ),
    ] {
        let dir = directory();
        let path = dir.0.join("inbox.json");
        let mut inbox = Inbox::open(path.clone(), &peer).unwrap();
        let (mut stored, mut own) = (0, 0);
        for index in 0..64 {
            // Plain entries are authenticated again, so each needs its own sealed packet. A
            // refused app message (its share is full) does not stop the own messages after it.
            let result = match &inner {
                Some(_) => {
                    let mut packet = packet.clone();
                    packet.id = Uuid::new_v4();
                    inbox.accept_inner(
                        &peer,
                        owner.public_key(),
                        &packet,
                        control_for(index),
                        1000,
                        None,
                    )
                }
                None => {
                    let packet = owner.seal(peer.public_key(), control_for(index)).unwrap();
                    inbox.accept(&peer, owner.public_key(), &packet, 1000)
                }
            };
            if result.is_ok() {
                stored += 1;
                own += usize::from(index >= 48);
            }
        }
        let bytes = fs::metadata(&path).unwrap().len();
        eprintln!("inbox {name}: {stored} entries ({own} own), file {bytes} bytes");
        assert_eq!(own, 16, "{name}: the own places hold");
        inbox_rows.push((name, stored, bytes));
    }
    assert_eq!(inbox_rows[0].1, 64);
    // 48 maximum control texts with both the envelope and the sealed inner payload (about 17 KB
    // each) pass the 768 KiB all-apps limit (E-15), so a few app messages are refused there.
    assert!((60..64).contains(&inbox_rows[1].1), "{inbox_rows:?}");
    assert_eq!(inbox_rows[2].1, 64);
    assert!(inbox_rows[3].1 < 64, "{inbox_rows:?}");
    assert!(
        inbox_rows
            .iter()
            .all(|(_, _, bytes)| *bytes <= 2 * 1024 * 1024)
    );

    // Outbox: a first flight sized ciphertext with a mailbox copy and an ASCII inner payload.
    let secure_sized = envelope_with(&owner, &peer, worst(1_246));
    let dir = directory();
    let path = dir.0.join("outbox.json");
    let mut outbox = Outbox::open(path.clone(), owner.id(), 1000).unwrap();
    let mut stored = 0;
    for _ in 0..crate::outbox::CAPACITY {
        let mut packet = secure_sized.clone();
        packet.id = Uuid::new_v4();
        let deposit = Deposit::new(relay(), Uuid::new_v4(), peer.public_key(), &packet).unwrap();
        if outbox
            .enqueue_inner(&owner, packet, &ascii_text(), 60_000, 1000, Some(deposit))
            .is_err()
        {
            break;
        }
        stored += 1;
    }
    let bytes = fs::metadata(&path).unwrap().len();
    eprintln!(
        "outbox 1246-byte ciphertext + mailbox copy + inner: {stored} entries, file {bytes} bytes"
    );
    assert_eq!(stored, 64, "{stored}");
    assert!(bytes <= 1024 * 1024);
}

#[test]
fn group_network_largest_batch_fits_inner_and_mailbox() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use pathweft_core::{Inner, MAX_GROUP_EVENTS, MAX_INNER_BYTES, group::MAX_EVENT_WIRE, ratchet};

    let (sender, recipient) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    // Use the full permitted wire budget, even if a version 1 event's fields leave spare bytes.
    let batch = Payload::GroupEvents {
        group_id: sender.id(),
        events: vec![URL_SAFE_NO_PAD.encode(vec![255; MAX_EVENT_WIRE]); MAX_GROUP_EVENTS],
    };
    let id = Uuid::new_v4();
    let inner = Inner::from_payload(id, &batch).unwrap();
    let plaintext = inner.to_bytes().unwrap();
    assert_eq!(Inner::from_bytes(&plaintext).unwrap(), inner);
    assert!(plaintext.len() <= MAX_INNER_BYTES);

    let hello = (
        1,
        ratchet::x25519_public_key(&pathweft_core::random_secret()),
    );
    let ratchet = ratchet::start_session(
        &sender,
        recipient.public_key(),
        Some(hello),
        *pathweft_core::random_secret(),
        *pathweft_core::random_secret(),
    )
    .unwrap();
    let (_, header, ciphertext) = ratchet.encrypt(&plaintext).unwrap();
    let envelope = sender
        .seal_with_id(
            recipient.public_key(),
            Payload::secure(&header, &ciphertext),
            id,
        )
        .unwrap();
    let plain = sender.seal(recipient.public_key(), batch).unwrap();
    let mailbox = relay();
    let label = Uuid::new_v4();
    let limit = crossover(16, MAX_CIPHERTEXT_BYTES, |n| {
        Deposit::new(
            mailbox,
            label,
            recipient.public_key(),
            &synthetic(&sender, &recipient, n),
        )
        .is_ok()
    });
    assert!(
        sender
            .seal(
                recipient.public_key(),
                Payload::Redelivery {
                    packet: envelope.clone()
                }
            )
            .is_err()
    );
    let mut worst = envelope.clone();
    worst.nonce.fill(255);
    worst.ciphertext.fill(255);
    assert!(envelope.ciphertext.len() <= limit);
    assert!(Deposit::new(mailbox, label, recipient.public_key(), &worst).is_ok());
    eprintln!(
        "group limits: inner={} plain_box={} secure_box={} secure_json={} worst_mailbox_crossover={}",
        plaintext.len(),
        plain.ciphertext.len(),
        envelope.ciphertext.len(),
        json_len(&envelope),
        limit
    );
}

#[test]
fn scoped_group_first_flight_fits_the_existing_frame_and_only_opens_in_its_group() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use pathweft_core::{
        Inner, MAX_GROUP_EVENTS, MAX_INNER_BYTES, ScopedGroup, ScopedGroupKind,
        group::MAX_EVENT_WIRE, random_secret, ratchet,
    };

    let sender = Identity::generate().unwrap();
    let recipient = Identity::generate().unwrap();
    let group = sender.id();
    let hello_secret = random_secret();
    let hello = (u64::MAX, ratchet::x25519_public_key(&hello_secret));
    let id = Uuid::new_v4();
    let inner = Inner::from_payload(
        id,
        &Payload::GroupEvents {
            group_id: group,
            events: vec![URL_SAFE_NO_PAD.encode(vec![255; MAX_EVENT_WIRE]); MAX_GROUP_EVENTS],
        },
    )
    .unwrap();
    let plaintext = inner.to_bytes().unwrap();
    let active = ratchet::start_group_session(
        &sender,
        recipient.public_key(),
        group,
        Some(hello),
        *random_secret(),
        *random_secret(),
    )
    .unwrap();
    let (active, header, ciphertext) = active.encrypt(&plaintext).unwrap();
    let body = serde_json::to_vec(&Payload::secure(&header, &ciphertext)).unwrap();
    let scoped = ScopedGroup::sign(
        &sender,
        recipient.public_key(),
        group,
        ScopedGroupKind::Secure,
        &body,
    )
    .unwrap();
    let mut envelope = sender
        .seal_with_id(recipient.public_key(), Payload::ScopedGroup(scoped), id)
        .unwrap();
    let Payload::ScopedGroup(received) = recipient.open(sender.public_key(), &envelope).unwrap()
    else {
        panic!("expected a scoped packet");
    };
    let payload = received
        .verify_payload(sender.public_key(), recipient.id())
        .unwrap()
        .unwrap();
    let (header, ciphertext) = payload.decode_secure().unwrap();
    assert!(
        ratchet::accept_first_flight_for(
            &recipient,
            sender.public_key(),
            Some(*hello_secret),
            &header,
            &ciphertext,
            *random_secret(),
        )
        .is_err()
    );
    assert!(
        ratchet::accept_group_first_flight(
            &recipient,
            sender.public_key(),
            recipient.id(),
            Some(*hello_secret),
            &header,
            &ciphertext,
            *random_secret(),
        )
        .is_err()
    );
    let (reply, opened) = ratchet::accept_group_first_flight(
        &recipient,
        sender.public_key(),
        group,
        Some(*hello_secret),
        &header,
        &ciphertext,
        *random_secret(),
    )
    .unwrap();
    assert_eq!(opened.as_slice(), plaintext.as_slice());
    assert_eq!(received.verify_inner(&opened).unwrap(), inner);
    for channel in [None, Some("test.app".parse().unwrap())] {
        let text = Inner::from_payload(id, &Payload::text("personal".into(), channel, 0)).unwrap();
        assert!(received.verify_inner(&text.to_bytes().unwrap()).is_err());
    }
    let outside = Inner::from_payload(
        id,
        &Payload::GroupEvents {
            group_id: recipient.id(),
            events: vec![URL_SAFE_NO_PAD.encode(vec![255; MAX_EVENT_WIRE]); MAX_GROUP_EVENTS],
        },
    )
    .unwrap();
    assert!(received.verify_inner(&outside.to_bytes().unwrap()).is_err());
    let (_, header, ciphertext) = reply.encrypt(b"reply").unwrap();
    let (_, opened) = active
        .decrypt(&header, &ciphertext, *random_secret())
        .unwrap();
    assert_eq!(&*opened, b"reply");
    envelope.nonce.fill(255);
    envelope.ciphertext.fill(255);
    let frame_bytes = json_len(&envelope);
    assert!(plaintext.len() <= MAX_INNER_BYTES);
    assert!(envelope.ciphertext.len() <= MAX_CIPHERTEXT_BYTES);
    assert!(frame_bytes <= wire::MAX_FRAME_BYTES);
    eprintln!(
        "scoped group: inner={} signed_body={} box={} worst_frame={}",
        plaintext.len(),
        body.len(),
        envelope.ciphertext.len(),
        frame_bytes,
    );
}

/// The page cursor adds a 32-byte id to `GroupHave`. A summary with the most tips, the largest
/// count and a cursor still fits the inner limit by a wide margin (E-7 part 2b second review).
#[test]
fn group_have_with_eight_tips_and_page_cursor_fits_inner() {
    use pathweft_core::{Inner, MAX_INNER_BYTES};

    let sender = Identity::generate().unwrap();
    let mut tips: Vec<_> = (0..8).map(|_| Identity::generate().unwrap().id()).collect();
    tips.sort();
    let have = Payload::GroupHave {
        group_id: sender.id(),
        tips,
        count: u16::MAX,
        digest: [255; 32],
        version_hint: 255,
        after: [255; 32],
    };
    have.validate().unwrap();
    let inner = Inner::from_payload(Uuid::new_v4(), &have).unwrap();
    let plaintext = inner.to_bytes().unwrap();
    assert_eq!(Inner::from_bytes(&plaintext).unwrap(), inner);
    assert!(plaintext.len() <= MAX_INNER_BYTES);
    assert!(plaintext.len() < MAX_INNER_BYTES / 2, "{}", plaintext.len());
    eprintln!("group have limits: inner={}", plaintext.len());
}

#[test]
fn contact_mailbox_longest_secure_first_flight_and_redelivery_fit() {
    use pathweft_core::{ContactMailbox, Inner, random_secret, ratchet};
    use std::net::{Ipv6Addr, SocketAddrV6};

    let owner = Identity::generate().unwrap();
    let peer = Identity::generate().unwrap();
    let relay = Identity::generate().unwrap();
    let address = SocketAddrV6::new(Ipv6Addr::from([0xab; 16]), u16::MAX, 0, 0).into();
    let id = Uuid::new_v4();
    let update = ContactMailbox::signed(
        &owner,
        peer.id(),
        id,
        u64::MAX,
        Some((relay.public_key(), Some(address), Uuid::new_v4())),
    )
    .unwrap();
    let payload = Payload::ContactMailbox(update.clone());
    let inner = Inner::ContactMailbox(update).to_bytes().unwrap();
    assert!(inner.len() <= 524, "{}", inner.len());
    let hello = ratchet::x25519_public_key(&random_secret());
    let session = ratchet::start_session(
        &owner,
        peer.public_key(),
        Some((u64::MAX, hello)),
        *random_secret(),
        *random_secret(),
    )
    .unwrap();
    let (_, header, ciphertext) = session.encrypt(&inner).unwrap();
    assert!(header.init.is_some());
    for kind in [payload, Payload::secure(&header, &ciphertext)] {
        let original = owner.seal_with_id(peer.public_key(), kind, id).unwrap();
        let worst = synthetic(&owner, &peer, original.ciphertext.len());
        assert!(json_len(&worst) <= HOP_ENVELOPE_JSON_BYTES);
        let wrapper = owner
            .seal(peer.public_key(), Payload::Redelivery { packet: worst })
            .unwrap();
        let frame = synthetic(&owner, &peer, wrapper.ciphertext.len());
        assert!(json_len(&frame) <= HOP_ENVELOPE_JSON_BYTES);
        assert!(json_len(&frame) <= wire::MAX_FRAME_BYTES);
    }
}

#[test]
fn group_messages_contact_wire_sizes() {
    use pathweft_core::{
        GroupMessageCapability, GroupMessageCopy, GroupMessageReceipt, Inner,
        group::{
            GroupMessage, MAX_GROUP_TEXT_BYTES, MAX_LOG_TIPS, MAX_MESSAGE_WIRE, MAX_SEEN,
            MAX_SIGNED_BYTES, Retract,
        },
        random_secret, ratchet,
    };

    let sender = Identity::generate().unwrap();
    let recipient = Identity::generate().unwrap();
    let group_id = sender.id();
    let seen = std::array::from_fn::<_, MAX_SEEN, _>(|index| [index as u8 + 1; 16]);
    let tips = std::array::from_fn::<_, MAX_LOG_TIPS, _>(|index| [index as u8 + 1; 8]);
    // A control character expands sixfold in JSON text. The signed binary text is instead
    // base64url, so this fixture is the same wire size as any other maximum-length text.
    let message = GroupMessage::sign(
        &sender,
        *group_id.as_bytes(),
        u64::MAX - 1,
        &seen,
        &tips,
        [255; 16],
        &"\u{1}".repeat(MAX_GROUP_TEXT_BYTES),
    )
    .unwrap();
    let retract = Retract::sign(
        &sender,
        *group_id.as_bytes(),
        u64::MAX,
        &seen,
        &tips,
        message.id(),
    )
    .unwrap();
    assert_eq!(message.wire().len(), MAX_MESSAGE_WIRE);
    assert_eq!(retract.wire().len(), MAX_SIGNED_BYTES);

    let id = Uuid::new_v4();
    let receipt = GroupMessageReceipt {
        group_id,
        message_id: id,
    };
    let hello_secret = *random_secret();
    let greeting = (u64::MAX, ratchet::x25519_public_key(&hello_secret));
    let initiator = ratchet::start_session(
        &sender,
        recipient.public_key(),
        Some(greeting),
        *random_secret(),
        *random_secret(),
    )
    .unwrap();

    for (name, payload, source_wire) in [
        (
            "message",
            Payload::GroupMsg(GroupMessageCopy::new(id, group_id, message.wire()).unwrap()),
            message.wire().len(),
        ),
        (
            "retract",
            Payload::GroupMsg(GroupMessageCopy::new(id, group_id, retract.wire()).unwrap()),
            retract.wire().len(),
        ),
        ("receipt", Payload::GroupMsgReceipt(receipt), 0),
        ("query", Payload::GroupMsgReceiptRequest(receipt), 0),
    ] {
        let inner = Inner::from_payload(id, &payload).unwrap();
        let inner_json = inner.to_bytes().unwrap();
        assert_eq!(Inner::from_bytes(&inner_json).unwrap(), inner);
        let (initiator, header, encrypted) = initiator.encrypt(&inner_json).unwrap();
        let (responder, opened) = ratchet::accept_first_flight_for(
            &recipient,
            sender.public_key(),
            Some(hello_secret),
            &header,
            &encrypted,
            *random_secret(),
        )
        .unwrap();
        assert_eq!(*opened, *inner_json);
        let first = Payload::secure(&header, &encrypted);
        assert_eq!(header.to_bytes().len(), 82);
        let (_, reply_header, reply_ciphertext) = responder.encrypt(&inner_json).unwrap();
        let (established, _) = initiator
            .decrypt(&reply_header, &reply_ciphertext, *random_secret())
            .unwrap();
        let (_, header, encrypted) = established.encrypt(&inner_json).unwrap();
        assert_eq!(header.to_bytes().len(), 41);
        let established = Payload::secure(&header, &encrypted);

        for (path, body) in [
            ("plain", payload),
            ("first", first),
            ("established", established),
        ] {
            let body_json = serde_json::to_vec(&body).unwrap();
            let envelope = sender
                .seal_with_id(recipient.public_key(), body.clone(), id)
                .unwrap();
            assert_eq!(
                recipient.open(sender.public_key(), &envelope).unwrap(),
                body
            );
            let worst = synthetic(&sender, &recipient, envelope.ciphertext.len());
            let worst_bytes = json_len(&worst);
            assert!(worst_bytes <= HOP_ENVELOPE_JSON_BYTES);
            assert!(worst_bytes <= wire::MAX_FRAME_BYTES);
            let wrapper_hop = sender
                .seal(
                    recipient.public_key(),
                    Payload::Redelivery { packet: worst },
                )
                .ok()
                .map(|envelope| {
                    json_len(&synthetic(&sender, &recipient, envelope.ciphertext.len()))
                });
            eprintln!(
                "group message {name} {path}: signed={source_wire}, payload={}, inner={}, ciphertext={}, worst envelope={worst_bytes}, worst wrapper={wrapper_hop:?}",
                body_json.len(),
                inner_json.len(),
                envelope.ciphertext.len(),
            );
        }
    }

    let probe = Payload::GroupMsgCapability(GroupMessageCapability {
        challenge: id,
        response: false,
    });
    let envelope = sender.seal(recipient.public_key(), probe.clone()).unwrap();
    assert_eq!(
        recipient.open(sender.public_key(), &envelope).unwrap(),
        probe
    );
    eprintln!(
        "group message capability: ciphertext={}, worst envelope={}",
        envelope.ciphertext.len(),
        json_len(&synthetic(&sender, &recipient, envelope.ciphertext.len()))
    );
}

/// Group messages to a group-only member (E-7 group messages, step 3b): a full-size message, a
/// retract, a receipt and a receipt query, each as the inner message of a scoped ratchet
/// `Secure` packet. The first flight carries a Hello ID (an 82-byte header), the established form
/// a 41-byte header. The worst case sets every ciphertext and nonce byte to 255. The path is one
/// direct hop, so the 32 KiB frame is the bound that matters; the discovery hop budget is
/// printed for comparison only (a group-only copy is never forwarded).
#[test]
fn group_messages_scoped_wire_sizes() {
    use pathweft_core::{
        GroupMessageCopy, GroupMessageReceipt, Inner, ScopedGroup, ScopedGroupKind,
        group::{
            GroupMessage, MAX_GROUP_TEXT_BYTES, MAX_LOG_TIPS, MAX_MESSAGE_WIRE, MAX_SEEN,
            MAX_SIGNED_BYTES, Retract,
        },
        random_secret, ratchet,
    };

    let sender = Identity::generate().unwrap();
    let recipient = Identity::generate().unwrap();
    let group = Identity::generate().unwrap().id();
    let seen = std::array::from_fn::<_, MAX_SEEN, _>(|index| [index as u8 + 1; 16]);
    let tips = std::array::from_fn::<_, MAX_LOG_TIPS, _>(|index| [index as u8 + 1; 8]);
    let message = GroupMessage::sign(
        &sender,
        *group.as_bytes(),
        u64::MAX - 1,
        &seen,
        &tips,
        [255; 16],
        &"\u{1}".repeat(MAX_GROUP_TEXT_BYTES),
    )
    .unwrap();
    let retract = Retract::sign(
        &sender,
        *group.as_bytes(),
        u64::MAX,
        &seen,
        &tips,
        message.id(),
    )
    .unwrap();
    assert_eq!(message.wire().len(), MAX_MESSAGE_WIRE);
    assert_eq!(retract.wire().len(), MAX_SIGNED_BYTES);

    let id = Uuid::new_v4();
    let receipt = GroupMessageReceipt {
        group_id: group,
        message_id: id,
    };
    let hello_secret = *random_secret();
    let hello = (u64::MAX, ratchet::x25519_public_key(&hello_secret));
    let initiator = ratchet::start_group_session(
        &sender,
        recipient.public_key(),
        group,
        Some(hello),
        *random_secret(),
        *random_secret(),
    )
    .unwrap();

    for (name, payload) in [
        (
            "message",
            Payload::GroupMsg(GroupMessageCopy::new(id, group, message.wire()).unwrap()),
        ),
        (
            "retract",
            Payload::GroupMsg(GroupMessageCopy::new(id, group, retract.wire()).unwrap()),
        ),
        ("receipt", Payload::GroupMsgReceipt(receipt)),
        ("query", Payload::GroupMsgReceiptRequest(receipt)),
    ] {
        let inner = Inner::from_payload(id, &payload).unwrap();
        let plaintext = inner.to_bytes().unwrap();
        let (initiator, header, encrypted) = initiator.encrypt(&plaintext).unwrap();
        assert_eq!(header.to_bytes().len(), 82);
        let (responder, opened) = ratchet::accept_group_first_flight(
            &recipient,
            sender.public_key(),
            group,
            Some(hello_secret),
            &header,
            &encrypted,
            *random_secret(),
        )
        .unwrap();
        assert_eq!(*opened, *plaintext);
        let first = (header, encrypted);
        let (_, reply_header, reply_ciphertext) = responder.encrypt(&plaintext).unwrap();
        let (established, _) = initiator
            .decrypt(&reply_header, &reply_ciphertext, *random_secret())
            .unwrap();
        let (_, header, encrypted) = established.encrypt(&plaintext).unwrap();
        assert_eq!(header.to_bytes().len(), 41);
        for (form, (header, encrypted)) in [
            ("first flight", first),
            ("established", (header, encrypted)),
        ] {
            let body = serde_json::to_vec(&Payload::secure(&header, &encrypted)).unwrap();
            // `sign` refuses a body over `MAX_BODY_BYTES` (6,144), and `seal_with_id` a box
            // plaintext over `MAX_PLAINTEXT_BYTES` (8,192): both succeeding is the fit.
            let scoped = ScopedGroup::sign(
                &sender,
                recipient.public_key(),
                group,
                ScopedGroupKind::Secure,
                &body,
            )
            .unwrap();
            let envelope = sender
                .seal_with_id(recipient.public_key(), Payload::ScopedGroup(scoped), id)
                .unwrap();
            let Payload::ScopedGroup(received) =
                recipient.open(sender.public_key(), &envelope).unwrap()
            else {
                panic!("expected a scoped packet");
            };
            // The wrong group never passes `verify_inner`, the right one does.
            assert_eq!(received.verify_inner(&plaintext).unwrap(), inner);
            let worst = synthetic(&sender, &recipient, envelope.ciphertext.len());
            let worst_bytes = json_len(&worst);
            assert!(envelope.ciphertext.len() <= MAX_CIPHERTEXT_BYTES);
            assert!(worst_bytes <= wire::MAX_FRAME_BYTES);
            // The group outbox keeps this packet as JSON in its file: the reserve must cover it.
            assert!(worst_bytes <= crate::groups::message_outbox::PACKET_RESERVE);
            eprintln!(
                "group message scoped {name} {form}: signed={}, inner={}, secure body={}, \
                 box ciphertext={}, worst envelope={worst_bytes} (frame {}, hop budget {})",
                match name {
                    "message" => message.wire().len(),
                    "retract" => retract.wire().len(),
                    _ => 0,
                },
                plaintext.len(),
                body.len(),
                envelope.ciphertext.len(),
                wire::MAX_FRAME_BYTES,
                HOP_ENVELOPE_JSON_BYTES,
            );
        }
    }
}

/// Group message catch-up frames (step 4a): worst-case Have page, Want, Sync batch (three items
/// worth of JSON around 1,560 raw bytes), number reply, on the contact plain and ratcheted
/// modes and over the scoped ratchet first flight and established forms. The design caps are
/// 3,072 B inner, 768 B Have page/number reply, 512 B Want, 2,634 B Sync, and a 32 KiB frame.
#[test]
fn group_messages_catchup_wire_sizes() {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use pathweft_core::{
        CatchupFingerprint, GroupMsgHave, GroupMsgSync, GroupMsgWant, Inner,
        MAX_CATCHUP_PAYLOAD_BYTES, MAX_HAVE_PAGE_BYTES, MAX_INNER_BYTES, MAX_NUMBER_REPLY_BYTES,
        MAX_SYNC_BYTES, MAX_WANT_BYTES, NumberProof, PageState, Payload, Required, ScopedGroup,
        ScopedGroupKind, SyncItem,
        group::{
            GroupMessage, MAX_GROUP_TEXT_BYTES, MAX_LOG_TIPS, MAX_MESSAGE_WIRE, MAX_SEEN,
            MAX_SIGNED_BYTES, Retract,
        },
        random_secret, ratchet,
    };

    let sender = Identity::generate().unwrap();
    let recipient = Identity::generate().unwrap();
    let group = Identity::generate().unwrap().id();
    let seen = std::array::from_fn::<_, MAX_SEEN, _>(|index| [index as u8 + 1; 16]);
    let tips = std::array::from_fn::<_, MAX_LOG_TIPS, _>(|index| [index as u8 + 1; 8]);
    let big = GroupMessage::sign(
        &sender,
        *group.as_bytes(),
        u64::MAX - 1,
        &seen,
        &tips,
        [255; 16],
        &"a".repeat(MAX_GROUP_TEXT_BYTES),
    )
    .unwrap();
    let small = GroupMessage::sign(
        &sender,
        *group.as_bytes(),
        u64::MAX - 2,
        &seen,
        &tips,
        [254; 16],
        &"b".repeat(MAX_GROUP_TEXT_BYTES - 116),
    )
    .unwrap();
    assert_eq!(big.wire().len(), MAX_MESSAGE_WIRE);
    assert_eq!(small.wire().len(), MAX_MESSAGE_WIRE - 116);
    let big_stub = big.stub().bytes().to_vec();
    assert_eq!(big_stub.len(), MAX_SIGNED_BYTES);

    let id = Uuid::new_v4();
    let fp = |byte: u8| CatchupFingerprint::new([byte; 16]);
    let mut items = vec![
        SyncItem::Message {
            wire: URL_SAFE_NO_PAD.encode(big.wire()),
        },
        SyncItem::Message {
            wire: URL_SAFE_NO_PAD.encode(small.wire()),
        },
    ];
    items.sort_by_key(|item| item.decode(group).unwrap().fingerprint());
    let mut unavailable = vec![fp(0); 3];
    for (index, item) in unavailable.iter_mut().enumerate() {
        *item = CatchupFingerprint::new([0xF0 + index as u8; 16]);
    }
    let mut deferred = vec![fp(0); 3];
    for (index, item) in deferred.iter_mut().enumerate() {
        *item = CatchupFingerprint::new([0x90 + index as u8; 16]);
    }
    unavailable.sort_unstable();
    deferred.sort_unstable();
    let sync = GroupMsgSync {
        id,
        group_id: group,
        items,
        unavailable,
        deferred,
    };
    sync.validate().unwrap();
    let sync_payload = Payload::GroupMsgSync(sync.clone());
    let sync_json = serde_json::to_vec(&sync_payload).unwrap();
    assert!(sync_json.len() <= MAX_SYNC_BYTES, "{}", sync_json.len());
    assert!(sync_json.len() <= MAX_CATCHUP_PAYLOAD_BYTES);

    // Worst-case Sync with 3 message items at the 3 * 520 raw-byte bound and five more
    // unavailable ids, fitting the 2,634 B Sync bound.
    let text_520 = 520 - (big.wire().len() - MAX_GROUP_TEXT_BYTES);
    let fit = |seq: u64, id: [u8; 16], ch: char| {
        GroupMessage::sign(
            &sender,
            *group.as_bytes(),
            seq,
            &seen,
            &tips,
            id,
            &ch.to_string().repeat(text_520),
        )
        .unwrap()
    };
    let first_520 = fit(u64::MAX - 3, [253; 16], 'c');
    let second_520 = fit(u64::MAX - 4, [252; 16], 'd');
    let third_520 = fit(u64::MAX - 5, [251; 16], 'e');
    assert_eq!(first_520.wire().len(), 520);
    assert_eq!(second_520.wire().len(), 520);
    assert_eq!(third_520.wire().len(), 520);
    let mut three_items = vec![
        SyncItem::Message {
            wire: URL_SAFE_NO_PAD.encode(first_520.wire()),
        },
        SyncItem::Message {
            wire: URL_SAFE_NO_PAD.encode(second_520.wire()),
        },
        SyncItem::Message {
            wire: URL_SAFE_NO_PAD.encode(third_520.wire()),
        },
    ];
    three_items.sort_by_key(|item| item.decode(group).unwrap().fingerprint());
    let item_fps: Vec<CatchupFingerprint> = three_items
        .iter()
        .map(|item| item.decode(group).unwrap().fingerprint())
        .collect();
    let mut five_unavailable: Vec<CatchupFingerprint> = (0..5)
        .map(|index| CatchupFingerprint::new([0xE0 + index as u8; 16]))
        .take(5)
        .collect();
    five_unavailable.retain(|candidate| !item_fps.contains(candidate));
    // Deterministic fillers collide only in principle; keep exactly five distinct ids.
    while five_unavailable.len() < 5 {
        let next = 0xE0 + five_unavailable.len() as u8;
        let candidate = CatchupFingerprint::new([next; 16]);
        if !item_fps.contains(&candidate) && !five_unavailable.contains(&candidate) {
            five_unavailable.push(candidate);
        }
    }
    five_unavailable.sort_unstable();
    let three_sync = GroupMsgSync {
        id,
        group_id: group,
        items: three_items,
        unavailable: five_unavailable,
        deferred: Vec::new(),
    };
    three_sync.validate().unwrap();
    let three_json = serde_json::to_vec(&Payload::GroupMsgSync(three_sync)).unwrap();
    assert!(
        three_json.len() <= MAX_SYNC_BYTES,
        "three-item Sync {} > {MAX_SYNC_BYTES}",
        three_json.len()
    );
    assert!(three_json.len() <= MAX_CATCHUP_PAYLOAD_BYTES);

    // A paired stub + retract proof at the raw 1,560 B bound with max status ids also fits.
    let retract =
        Retract::sign(&sender, *group.as_bytes(), u64::MAX, &seen, &tips, big.id()).unwrap();
    assert_eq!(retract.wire().len(), MAX_SIGNED_BYTES);
    let paired_item = SyncItem::RetractedStub {
        stub: URL_SAFE_NO_PAD.encode(&big_stub),
        retract_wire: URL_SAFE_NO_PAD.encode(retract.wire()),
    };
    let paired_fp = paired_item.decode(group).unwrap().fingerprint();
    let small_fp = SyncItem::Message {
        wire: URL_SAFE_NO_PAD.encode(small.wire()),
    }
    .decode(group)
    .unwrap()
    .fingerprint();
    let mut paired_items = vec![paired_item];
    if small_fp != paired_fp {
        paired_items.push(SyncItem::Message {
            wire: URL_SAFE_NO_PAD.encode(small.wire()),
        });
    }
    paired_items.sort_by_key(|item| item.decode(group).unwrap().fingerprint());
    let paired_fps: Vec<CatchupFingerprint> = paired_items
        .iter()
        .map(|item| item.decode(group).unwrap().fingerprint())
        .collect();
    let mut paired_status: Vec<CatchupFingerprint> = Vec::new();
    let mut filler = 0x80_u8;
    while paired_status.len() + paired_items.len() < 8 {
        let candidate = CatchupFingerprint::new([filler; 16]);
        if !paired_fps.contains(&candidate) && !paired_status.contains(&candidate) {
            paired_status.push(candidate);
        }
        filler = filler.wrapping_add(1);
    }
    paired_status.sort_unstable();
    let paired_sync = GroupMsgSync {
        id,
        group_id: group,
        items: paired_items,
        unavailable: paired_status,
        deferred: Vec::new(),
    };
    paired_sync.validate().unwrap();
    let paired_json = serde_json::to_vec(&Payload::GroupMsgSync(paired_sync)).unwrap();
    assert!(
        paired_json.len() <= MAX_SYNC_BYTES,
        "paired proof Sync {} > {MAX_SYNC_BYTES}",
        paired_json.len()
    );

    let mut want_ids: Vec<CatchupFingerprint> = (0..8).map(|i| fp(0x10 + i)).collect();
    want_ids.sort_unstable();
    let want = GroupMsgWant {
        id,
        group_id: group,
        ids: want_ids.clone(),
    };
    want.validate().unwrap();
    let want_json = serde_json::to_vec(&Payload::GroupMsgWant(want)).unwrap();
    assert!(want_json.len() <= MAX_WANT_BYTES, "{}", want_json.len());

    let mut page_fps = want_ids.clone();
    page_fps.sort_unstable();
    let have = GroupMsgHave::Page {
        id,
        group_id: group,
        after: Required::none(),
        next: Required::some(*page_fps.last().unwrap()),
        state: PageState::Page,
        items: page_fps,
        digest: Required::none(),
    };
    have.validate().unwrap();
    let have_json = serde_json::to_vec(&Payload::GroupMsgHave(have)).unwrap();
    assert!(
        have_json.len() <= MAX_HAVE_PAGE_BYTES,
        "{}",
        have_json.len()
    );

    let number = GroupMsgHave::NumberReply {
        id,
        group_id: group,
        proof: Required::some(NumberProof::Stub {
            wire: URL_SAFE_NO_PAD.encode(&big_stub),
        }),
    };
    number.validate().unwrap();
    let number_json = serde_json::to_vec(&Payload::GroupMsgHave(number)).unwrap();
    assert!(
        number_json.len() <= MAX_NUMBER_REPLY_BYTES,
        "{}",
        number_json.len()
    );

    // A retract and a paired proof still fit the same Sync budget when returned together.
    assert!(retract.wire().len() + big_stub.len() <= 1560);

    let inner = Inner::GroupMsgSync(sync);
    let inner_json = inner.to_bytes().unwrap();
    assert!(inner_json.len() <= MAX_CATCHUP_PAYLOAD_BYTES);
    assert!(inner_json.len() <= MAX_INNER_BYTES);

    // Contact path: plain payload, ratchet first flight and established form.
    let hello_secret = *random_secret();
    let greeting = (u64::MAX, ratchet::x25519_public_key(&hello_secret));
    let initiator = ratchet::start_session(
        &sender,
        recipient.public_key(),
        Some(greeting),
        *random_secret(),
        *random_secret(),
    )
    .unwrap();
    let (initiator, header, encrypted) = initiator.encrypt(&inner_json).unwrap();
    let (responder, opened) = ratchet::accept_first_flight_for(
        &recipient,
        sender.public_key(),
        Some(hello_secret),
        &header,
        &encrypted,
        *random_secret(),
    )
    .unwrap();
    assert_eq!(*opened, *inner_json);
    let first = Payload::secure(&header, &encrypted);
    let (_, reply_header, reply_ciphertext) = responder.encrypt(&inner_json).unwrap();
    let (established, _) = initiator
        .decrypt(&reply_header, &reply_ciphertext, *random_secret())
        .unwrap();
    let (_, header, encrypted) = established.encrypt(&inner_json).unwrap();
    let established = Payload::secure(&header, &encrypted);
    for (name, body) in [
        ("plain", sync_payload.clone()),
        ("first", first),
        ("established", established),
    ] {
        let envelope = sender
            .seal_with_id(recipient.public_key(), body.clone(), id)
            .unwrap();
        assert_eq!(
            recipient.open(sender.public_key(), &envelope).unwrap(),
            body
        );
        assert!(envelope.ciphertext.len() <= MAX_CIPHERTEXT_BYTES);
        let worst = synthetic(&sender, &recipient, envelope.ciphertext.len());
        let worst_bytes = json_len(&worst);
        assert!(
            worst_bytes <= wire::MAX_FRAME_BYTES,
            "contact catch-up {name}: {worst_bytes}"
        );
        eprintln!(
            "group catchup contact {name}: inner={}, ciphertext={}, worst envelope={worst_bytes}",
            inner_json.len(),
            envelope.ciphertext.len()
        );
    }

    // Scoped path: inside the scoped ratchet, both first flight and established.
    let group_hello_secret = *random_secret();
    let group_greeting = (u64::MAX, ratchet::x25519_public_key(&group_hello_secret));
    let initiator = ratchet::start_group_session(
        &sender,
        recipient.public_key(),
        group,
        Some(group_greeting),
        *random_secret(),
        *random_secret(),
    )
    .unwrap();
    let (initiator, header, encrypted) = initiator.encrypt(&inner_json).unwrap();
    let (responder, opened) = ratchet::accept_group_first_flight(
        &recipient,
        sender.public_key(),
        group,
        Some(group_hello_secret),
        &header,
        &encrypted,
        *random_secret(),
    )
    .unwrap();
    assert_eq!(*opened, *inner_json);
    let first = (header, encrypted);
    let (_, reply_header, reply_ciphertext) = responder.encrypt(&inner_json).unwrap();
    let (established, _) = initiator
        .decrypt(&reply_header, &reply_ciphertext, *random_secret())
        .unwrap();
    let (_, header, encrypted) = established.encrypt(&inner_json).unwrap();
    for (name, (header, encrypted)) in [
        ("first flight", first),
        ("established", (header, encrypted)),
    ] {
        let body = serde_json::to_vec(&Payload::secure(&header, &encrypted)).unwrap();
        let scoped = ScopedGroup::sign(
            &sender,
            recipient.public_key(),
            group,
            ScopedGroupKind::Secure,
            &body,
        )
        .unwrap();
        let envelope = sender
            .seal_with_id(recipient.public_key(), Payload::ScopedGroup(scoped), id)
            .unwrap();
        assert!(envelope.ciphertext.len() <= MAX_CIPHERTEXT_BYTES);
        let worst = synthetic(&sender, &recipient, envelope.ciphertext.len());
        let worst_bytes = json_len(&worst);
        assert!(
            worst_bytes <= wire::MAX_FRAME_BYTES,
            "scoped catch-up {name}: {worst_bytes}"
        );
        eprintln!(
            "group catchup scoped {name}: inner={}, secure body={}, ciphertext={}, worst envelope={worst_bytes}",
            inner_json.len(),
            body.len(),
            envelope.ciphertext.len(),
        );
    }
}

/// E-128: the owner's unpaged conversations answer carries incoming IDs for every contact so the
/// app can count unread locally. With the most contacts allowed, every conversation at its full
/// retained history and one chat also holding the live inbox, the JSON stays bounded. The JNI
/// bridge has no reply limit (only requests are capped at 128 KiB); this ceiling keeps the
/// answer well inside a few megabytes and catches any accidental growth in the per-chat list.
#[test]
fn the_worst_conversations_answer_stays_bounded_at_the_most_contacts() {
    let contacts = crate::node::MAX_CONTACTS;
    let bound = crate::node::personal_chat::INCOMING_IDS;
    assert!(bound >= crate::history::KEEP + crate::inbox::CAPACITY);
    let last = json!({
        "author": "a".repeat(64),
        "kind": "message",
        "message_id": Uuid::new_v4(),
        "received_at_ms": u64::MAX,
        "text": "\u{1}".repeat(MAX_TEXT_BYTES),
        "plain_after_secure": true,
        "unconfirmed": true,
    });
    let mut rows = Vec::with_capacity(contacts);
    let mut total_ids = 0usize;
    for index in 0..contacts {
        // One chat can hold both its history and the whole live inbox; the rest hold history only.
        let count = if index == 0 {
            crate::history::KEEP + crate::inbox::CAPACITY
        } else {
            crate::history::KEEP
        };
        total_ids += count;
        let incoming: Vec<Uuid> = (0..count).map(|_| Uuid::new_v4()).collect();
        rows.push(json!({
            "contact": format!("{index:064x}"),
            "last": last,
            "incoming": incoming,
        }));
    }
    let contact_ids: Vec<String> = (0..contacts).map(|index| format!("{index:064x}")).collect();
    let answer = crate::Response::success(json!({"conversations": rows, "contacts": contact_ids}));
    let bytes = serde_json::to_vec(&answer).unwrap().len();
    eprintln!(
        "worst conversations answer: {bytes} bytes for {contacts} contacts and {total_ids} incoming IDs"
    );
    assert!(
        bytes <= 4 * 1024 * 1024,
        "conversations answer {bytes} bytes exceeds 4 MiB"
    );
}

/// Step P2 (large-items design section 4.2): the measured size of one 3,072-byte item
/// piece through every route an envelope can take. The piece payload is the P1 format
/// (`Payload::ItemPiece { item_id, index, data }`, data the URL-safe-no-pad base64 of
/// the AEAD-sealed piece), built here as JSON of exactly that shape and sealed through
/// the same protected-content overhead a real seal pays (measured below from a small
/// real seal), because the item format itself lands in P1. Typical rows use the
/// pseudo-random ciphertext of [`typical`]; worst rows use all-`255` ciphertext (three
/// decimal digits plus a comma per byte in the envelope JSON).
#[test]
fn item_piece_sizes_through_every_route() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use pathweft_core::internet::carrier::{MAX_SIZE as CARRIER_MAX, encode_carrier};

    let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    // Protected-content overhead: everything `Identity::seal` adds around the payload
    // JSON (domain, version, ids, source, destination). Fixed lengths, measured here.
    let probe_payload = Payload::Text {
        text: "x".into(),
        reply: None,
        sent_at_ms: 0,
    };
    let probe = a.seal(b.public_key(), probe_payload.clone()).unwrap();
    let overhead = probe.ciphertext.len() - 16 - serde_json::to_vec(&probe_payload).unwrap().len();
    eprintln!("protected content overhead {overhead}");
    assert_eq!(overhead, 252);

    let item_id = Uuid::from_u128(1);
    let piece = |data_len: usize, index: u32, fill: fn(usize) -> Vec<u8>| {
        // Sealed piece: plaintext plus the 16-byte AEAD tag, then base64url-no-pad.
        let sealed = fill(data_len + 16);
        let data = URL_SAFE_NO_PAD.encode(&sealed);
        let payload_json = serde_json::json!({
            "kind": "item_piece",
            "item_id": item_id.to_string(),
            "index": index,
            "data": data,
        })
        .to_string()
        .len();
        let plaintext = overhead + payload_json;
        let ciphertext = plaintext + 16;
        let envelope = envelope_with(&a, &b, fill(ciphertext));
        (
            payload_json,
            plaintext,
            ciphertext,
            json_len(&envelope),
            envelope,
        )
    };

    let (payload_len, plaintext, ciphertext, typical_json, typical_env) = piece(3072, 0, typical);
    let (_, _, _, worst_json, worst_env) = piece(3072, 0, worst);
    eprintln!(
        "full piece: payload_json={payload_len} plaintext={plaintext} ciphertext={ciphertext} envelope_json_typical={typical_json} envelope_json_worst={worst_json} sealed_hop_typical={} carrier={}",
        typical_json + 48 + 15,
        encode_carrier(&typical_env).unwrap().len()
    );
    // Pinned measurements (28 December 2026): sealed piece 3,088 bytes, 4,118 base64
    // characters, payload JSON 4,208, plaintext 4,460, envelope ciphertext 4,476.
    assert_eq!((payload_len, plaintext, ciphertext), (4208, 4460, 4476));
    assert_eq!((typical_json, worst_json), (16288, 18258));
    assert_eq!(encode_carrier(&typical_env).unwrap().len(), 4585);
    // The piece must fit where a text fits: the 32 KiB frame and the discovery hop
    // (worst-case digits included), and its plaintext must seal at all.
    assert_eq!(plaintext + 16, ciphertext);
    assert!(plaintext <= MAX_PLAINTEXT_BYTES, "{plaintext}");
    assert!(typical_json <= wire::MAX_FRAME_BYTES, "{typical_json}");
    assert!(worst_json <= wire::MAX_FRAME_BYTES, "{worst_json}");
    assert!(typical_json <= HOP_ENVELOPE_JSON_BYTES, "{typical_json}");
    assert!(worst_json <= HOP_ENVELOPE_JSON_BYTES, "{worst_json}");
    assert!(encode_carrier(&typical_env).unwrap().len() <= CARRIER_MAX);
    assert!(encode_carrier(&worst_env).unwrap().len() <= CARRIER_MAX);
    // Over the relay bulk threshold on a relaying phone (design section 4.6), while an
    // ordinary maximum text stays under it.
    let threshold = crate::protected::RELAY_BULK_THRESHOLD_BYTES;
    assert!(typical_json > threshold, "{typical_json} vs {threshold}");
    assert!(worst_json > threshold, "{worst_json} vs {threshold}");
    let text_env = a
        .seal(
            b.public_key(),
            Payload::Text {
                text: "a".repeat(MAX_TEXT_BYTES),
                reply: None,
                sent_at_ms: 0,
            },
        )
        .unwrap();
    assert!(json_len(&text_env) <= threshold, "{}", json_len(&text_env));

    // A piece is never wrapped or deposited, and must not fit there by accident: the
    // redelivery wrapper and the sealed mailbox copy both refuse it (measured).
    let wrapped = a.seal(
        b.public_key(),
        Payload::Redelivery {
            packet: typical_env.clone(),
        },
    );
    eprintln!("full piece redelivery wrapper: {wrapped:?}");
    assert!(matches!(wrapped, Err(Error::InvalidText)));
    let deposit = Deposit::new(relay(), Uuid::new_v4(), b.public_key(), &typical_env);
    eprintln!(
        "full piece mailbox copy: {}",
        match &deposit {
            Ok(d) => format!("sealed {}", d.copy.sealed.len()),
            Err(e) => format!("refused ({e})"),
        }
    );
    assert!(
        deposit.is_err(),
        "a piece must not fit a sealed mailbox copy"
    );

    // The largest photo (200 KiB + 6 KiB thumbnail = 69 pieces: 68 full, last 2,048
    // bytes) on the wire, typical digits.
    let (_, _, _, last_json, _) = piece(2048, 68, typical);
    let total = 68 * typical_json + last_json;
    eprintln!(
        "largest photo: 69 pieces, envelope JSON typical total {total} (last piece {last_json})"
    );
    assert_eq!((last_json, total), (11424, 1_119_008));
}

/// E-139 caption: a 500-character caption of 4-byte characters (2,000 UTF-8 bytes) in a
/// photo offer still fits every route: a person's ratchet envelope (Bluetooth/direct frame
/// and internet carrier), a group's scoped envelope, and the store offer with its place.
#[test]
fn max_caption_photo_offer_fits_every_route() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use pathweft_core::internet::carrier::{MAX_SIZE as CARRIER_MAX, encode_carrier};
    use pathweft_core::{
        Inner, ItemKind, MAX_CAPTION_CHARS, MAX_INNER_BYTES, PhotoMeta, StorePlace, ratchet,
    };

    let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let caption: String = (0..MAX_CAPTION_CHARS)
        .map(|i| char::from_u32(0x1F300 + i as u32).unwrap())
        .collect();
    assert_eq!(caption.len(), 2_000);
    let item_id = Uuid::new_v4();
    let offer = |store: Option<StorePlace>| Inner::ItemOffer {
        item_id,
        item_kind: ItemKind::Photo,
        group_id: None,
        total_len: 206_000,
        piece_size: 3072,
        piece_count: 68,
        hash: [9; 32],
        expiry_ms: 1_800_000_000_000,
        sent_at_ms: 0,
        key: [3; 32],
        photo: Some(PhotoMeta {
            thumbnail_len: 512,
            width: 1280,
            height: 960,
            caption: Some(caption.clone()),
        }),
        voice: None,
        duration_ms: None,
        codec: None,
        page: None,
        store,
    };

    // Person: ratchet-encrypted offer in a protected envelope.
    let hello = ratchet::x25519_public_key(&pathweft_core::random_secret());
    let session = ratchet::start_session(
        &a,
        b.public_key(),
        Some((u64::MAX, hello)),
        *pathweft_core::random_secret(),
        *pathweft_core::random_secret(),
    )
    .unwrap();
    for (name, inner) in [
        ("nearby", offer(None)),
        (
            "store",
            offer(Some(StorePlace {
                object_id: [5; 16],
                delete_token: [6; 16],
            })),
        ),
    ] {
        let inner_bytes = inner.to_bytes().unwrap();
        assert!(
            inner_bytes.len() <= MAX_INNER_BYTES,
            "{name}: {}",
            inner_bytes.len()
        );
        let (_, header, ciphertext) = session.encrypt(&inner_bytes).unwrap();
        let envelope = a
            .seal(b.public_key(), Payload::secure(&header, &ciphertext))
            .unwrap();
        assert!(envelope.ciphertext.len() <= MAX_CIPHERTEXT_BYTES);
        let worst = synthetic(&a, &b, envelope.ciphertext.len());
        let frame = json_len(&worst);
        assert!(frame <= wire::MAX_FRAME_BYTES, "{name} frame: {frame}");
        assert!(frame <= HOP_ENVELOPE_JSON_BYTES, "{name} hop: {frame}");
        let carrier = encode_carrier(&envelope).unwrap();
        assert!(
            carrier.len() <= CARRIER_MAX,
            "{name} carrier: {}",
            carrier.len()
        );
        eprintln!(
            "max caption offer {name}: inner={} ciphertext={} frame={} carrier={}",
            inner_bytes.len(),
            envelope.ciphertext.len(),
            frame,
            carrier.len()
        );
    }

    // Group fan-out: the same offer (nearby and with a store place) inside the scoped
    // group ratchet and signature, every bound as for the person routes above.
    let group: pathweft_core::NodeId = "07".repeat(32).parse().unwrap();
    let group_hello = *pathweft_core::random_secret();
    let group_session = ratchet::start_group_session(
        &a,
        b.public_key(),
        group,
        Some((u64::MAX, ratchet::x25519_public_key(&group_hello))),
        *pathweft_core::random_secret(),
        *pathweft_core::random_secret(),
    )
    .unwrap();
    for (name, mut scoped_offer) in [
        ("nearby", offer(None)),
        (
            "store",
            offer(Some(StorePlace {
                object_id: [5; 16],
                delete_token: [6; 16],
            })),
        ),
    ] {
        if let Inner::ItemOffer { group_id, .. } = &mut scoped_offer {
            *group_id = Some(group);
        }
        let inner_bytes = scoped_offer.to_bytes().unwrap();
        assert!(
            inner_bytes.len() <= MAX_INNER_BYTES,
            "group {name}: inner={}",
            inner_bytes.len()
        );
        let (_, header, ciphertext) = group_session.encrypt(&inner_bytes).unwrap();
        let body = serde_json::to_vec(&Payload::secure(&header, &ciphertext)).unwrap();
        let scoped = pathweft_core::ScopedGroup::sign(
            &a,
            b.public_key(),
            group,
            pathweft_core::ScopedGroupKind::Secure,
            &body,
        )
        .unwrap();
        let envelope = a
            .seal(b.public_key(), Payload::ScopedGroup(scoped))
            .unwrap();
        assert!(
            envelope.ciphertext.len() <= MAX_CIPHERTEXT_BYTES,
            "group {name}: ciphertext={}",
            envelope.ciphertext.len()
        );
        let worst = synthetic(&a, &b, envelope.ciphertext.len());
        let frame = json_len(&worst);
        assert!(
            frame <= wire::MAX_FRAME_BYTES,
            "group {name} frame: {frame}"
        );
        assert!(
            frame <= HOP_ENVELOPE_JSON_BYTES,
            "group {name} hop: {frame}"
        );
        let carrier = encode_carrier(&envelope).unwrap();
        assert!(
            carrier.len() <= CARRIER_MAX,
            "group {name} carrier: {}",
            carrier.len()
        );
        let scoped_body = URL_SAFE_NO_PAD.encode(&body);
        assert!(
            scoped_body.len() <= MAX_PLAINTEXT_BYTES / 4 * 3,
            "group {name} scoped body: {}",
            scoped_body.len()
        );
        eprintln!(
            "max caption group offer {name}: inner={} scoped body={} ciphertext={} frame={} carrier={}",
            inner_bytes.len(),
            scoped_body.len(),
            envelope.ciphertext.len(),
            frame,
            carrier.len()
        );
    }
}
