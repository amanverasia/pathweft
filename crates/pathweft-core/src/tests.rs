use super::*;

#[test]
fn app_channel_names_are_validated_at_the_json_boundary() {
    let name = "org.example.chat_2";
    let channel: AppChannel = name.parse().unwrap();
    assert_eq!(serde_json::to_value(&channel).unwrap(), name);
    let too_long = format!("org.{}", "x".repeat(MAX_CHANNEL_BYTES));
    for invalid in [
        "",
        "chat",
        "org..chat",
        "org.Chat",
        "org.1chat",
        "org.話",
        &too_long,
    ] {
        assert!(invalid.parse::<AppChannel>().is_err());
        assert!(serde_json::from_value::<AppChannel>(serde_json::json!(invalid)).is_err());
    }
}
use uuid::Uuid;

fn message(a: &Identity, c: &Identity) -> Envelope {
    a.seal(
        c.public_key(),
        Payload::Text {
            sent_at_ms: 0,
            reply: None,
            text: "secret test text".into(),
        },
    )
    .unwrap()
}

#[test]
fn encrypted_roundtrip_and_private_key_import() {
    let a = Identity::generate().unwrap();
    let c = Identity::generate().unwrap();
    let restored = Identity::from_seed(*a.seed_bytes()).unwrap();
    assert_eq!(a.id(), restored.id());
    let packet = message(&a, &c);
    assert!(!packet.ciphertext.windows(6).any(|w| w == b"secret"));
    assert_eq!(
        c.open(a.public_key(), &packet).unwrap(),
        Payload::Text {
            sent_at_ms: 0,
            reply: None,
            text: "secret test text".into()
        }
    );
}

#[test]
fn relay_cannot_decrypt_and_tampering_fails() {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    let c = Identity::generate().unwrap();
    let packet = message(&a, &c);
    assert!(b.open(a.public_key(), &packet).is_err());
    let mut retargeted = packet.clone();
    retargeted.destination = b.id();
    assert!(b.open(a.public_key(), &retargeted).is_err());
    let mut tampered = packet.clone();
    tampered.ciphertext[0] ^= 1;
    assert!(c.open(a.public_key(), &tampered).is_err());
    let mut changed_id = packet.clone();
    changed_id.id = Uuid::new_v4();
    assert!(matches!(
        c.open(a.public_key(), &changed_id),
        Err(Error::HeaderMismatch)
    ));
    let mut changed_nonce = packet.clone();
    changed_nonce.nonce[0] ^= 1;
    assert!(c.open(a.public_key(), &changed_nonce).is_err());
    assert!(c.open(b.public_key(), &packet).is_err());
}

#[test]
fn bounds_and_key_validation() {
    let a = Identity::generate().unwrap();
    let c = Identity::generate().unwrap();
    for size in [0, MAX_TEXT_BYTES + 1] {
        assert!(
            a.seal(
                c.public_key(),
                Payload::Text {
                    sent_at_ms: 0,
                    reply: None,
                    text: "a".repeat(size)
                }
            )
            .is_err()
        );
    }
    assert!(
        a.seal(
            c.public_key(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: "a".repeat(MAX_TEXT_BYTES)
            }
        )
        .is_ok()
    );
    assert!(
        a.seal(
            a.public_key(),
            Payload::Receipt {
                message_id: Uuid::new_v4()
            }
        )
        .is_err()
    );
    assert!(Identity::from_seed([0; 32]).is_err());
    assert!("abc".parse::<PublicKey>().is_err());
    let mut packet = message(&a, &c);
    packet.version += 1;
    assert!(packet.validate().is_err());
    packet.version = VERSION;
    packet.remaining_hops = MAX_HOPS + 1;
    assert!(packet.validate().is_err());
    packet.remaining_hops = 1;
    packet.ciphertext.resize(MAX_CIPHERTEXT_BYTES + 1, 0);
    assert!(packet.validate().is_err());
}

#[test]
fn routing_budget_duplicate_and_unconfirmed_delivery() {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    let c = Identity::generate().unwrap();
    let mut relay = Router::new(b.id(), true);
    relay.set_route(c.id(), "C").unwrap();
    let mut packet = message(&a, &c);
    packet.remaining_hops = 1;
    let mut duplicate = packet.clone();
    assert_eq!(
        relay.route(&mut packet, Origin::Network).unwrap(),
        Action::Forward("C")
    );
    assert_eq!(packet.remaining_hops, 0);
    assert_eq!(
        relay.route(&mut duplicate, Origin::Network).unwrap(),
        Action::Drop(DropReason::Duplicate)
    );
    let mut destination = Router::<&str>::new(c.id(), false);
    assert_eq!(
        destination.route(&mut packet, Origin::Network).unwrap(),
        Action::Deliver
    );
    assert_eq!(
        destination.route(&mut packet, Origin::Network).unwrap(),
        Action::Deliver
    );
    c.open(a.public_key(), &packet).unwrap();
    assert!(destination.confirm_delivery(packet.id));
    assert!(!destination.confirm_delivery(packet.id));
    assert_eq!(
        destination.route(&mut packet, Origin::Network).unwrap(),
        Action::Drop(DropReason::Duplicate)
    );
    let mut exhausted = message(&a, &c);
    exhausted.remaining_hops = 0;
    assert_eq!(
        relay.route(&mut exhausted, Origin::Network).unwrap(),
        Action::Drop(DropReason::HopsExhausted)
    );
}

#[test]
fn opt_out_preserves_endpoint_use_and_no_route_is_explicit() {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    let c = Identity::generate().unwrap();
    let mut router = Router::new(b.id(), false);
    router.set_route(c.id(), "C").unwrap();
    assert_eq!(
        router.route(&mut message(&a, &c), Origin::Network).unwrap(),
        Action::Drop(DropReason::RelayDisabled)
    );
    assert_eq!(
        router.route(&mut message(&b, &c), Origin::Local).unwrap(),
        Action::Forward("C")
    );
    assert_eq!(
        router.route(&mut message(&a, &b), Origin::Network).unwrap(),
        Action::Deliver
    );
    let mut other = Router::<&str>::new(a.id(), true);
    assert_eq!(
        other.route(&mut message(&a, &c), Origin::Local).unwrap(),
        Action::Drop(DropReason::NoRoute)
    );
    assert!(other.route(&mut message(&b, &c), Origin::Local).is_err());
}

#[test]
fn unsent_local_resume_uses_current_route_but_network_duplicates_still_drop() {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    let mut router = Router::new(a.id(), false);
    router.set_route(b.id(), "old").unwrap();
    let original = message(&a, &b);
    let mut first = original.clone();
    assert_eq!(
        router.resume_local(&mut first).unwrap(),
        Action::Forward("old")
    );
    router.set_route(b.id(), "new").unwrap();
    let mut resumed = original.clone();
    assert_eq!(
        router.resume_local(&mut resumed).unwrap(),
        Action::Forward("new")
    );
    assert_eq!(resumed.remaining_hops, DEFAULT_HOPS - 1);
    assert_eq!(
        router.route(&mut resumed, Origin::Network).unwrap(),
        Action::Drop(DropReason::Duplicate)
    );
    assert!(router.resume_local(&mut message(&b, &a)).is_err());
}

#[test]
fn receipt_queries_are_authenticated_and_content_hash_ignores_only_hop_budget() {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    let id = Uuid::new_v4();
    let query = a
        .seal(b.public_key(), Payload::ReceiptRequest { message_id: id })
        .unwrap();
    assert_eq!(
        b.open(a.public_key(), &query).unwrap(),
        Payload::ReceiptRequest { message_id: id }
    );
    assert!(
        a.seal(
            b.public_key(),
            Payload::ReceiptRequest {
                message_id: Uuid::nil()
            }
        )
        .is_err()
    );
    let hash = query.content_hash();
    let mut changed = query.clone();
    changed.remaining_hops = 0;
    assert_eq!(hash, changed.content_hash());
    changed.nonce[0] ^= 1;
    assert_ne!(hash, changed.content_hash());
    changed = query.clone();
    changed.ciphertext[0] ^= 1;
    assert_ne!(hash, changed.content_hash());
    assert!(b.open(a.public_key(), &changed).is_err());
}

#[test]
fn redelivery_wraps_maximum_text_without_changing_the_original_message() {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    let original = a
        .seal(
            b.public_key(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: "🌍".repeat(MAX_TEXT_BYTES / 4),
            },
        )
        .unwrap();
    let retry = a
        .seal(
            b.public_key(),
            Payload::Redelivery {
                packet: original.clone(),
            },
        )
        .unwrap();
    assert_ne!(retry.id, original.id);
    let Payload::Redelivery { packet } = b.open(a.public_key(), &retry).unwrap() else {
        panic!("wrong payload")
    };
    assert_eq!(packet, original);
    assert_eq!(
        b.open(a.public_key(), &packet).unwrap(),
        Payload::Text {
            sent_at_ms: 0,
            reply: None,
            text: "🌍".repeat(MAX_TEXT_BYTES / 4)
        }
    );
    let mut changed_budget = original.clone();
    changed_budget.remaining_hops -= 1;
    assert!(
        a.seal(
            b.public_key(),
            Payload::Redelivery {
                packet: changed_budget
            }
        )
        .is_err()
    );
}

#[test]
fn forwarding_cache_is_bounded() {
    let a = Identity::generate().unwrap();
    let b = Identity::generate().unwrap();
    let c = Identity::generate().unwrap();
    let mut router = Router::new(b.id(), true);
    router.set_route(c.id(), "C").unwrap();
    let mut packet = message(&a, &c);
    let first = packet.clone();
    for _ in 0..=crate::router::SEEN_CAPACITY {
        router.route(&mut packet, Origin::Network).unwrap();
        packet.id = Uuid::new_v4();
        packet.remaining_hops = DEFAULT_HOPS;
    }
    assert_eq!(
        router.route(&mut first.clone(), Origin::Network).unwrap(),
        Action::Forward("C")
    );
}

/// A real public identity made from a seed (bytes `first`, `first + 1`, ...). Expected card and
/// code values below were computed with `scripts/identity_v2_reference.py` plus an independent
/// SHA-256 implementation of the card and code rules in `docs/identity-v2-spec.md`.
fn key_from(first: u8) -> PublicKey {
    Identity::from_seed(std::array::from_fn(|i| first.wrapping_add(i as u8)))
        .unwrap()
        .public_key()
}

const KEY_A: &str = "54b7c76752ace3bdaac6a31e853c4eee16b01fe42c3382848a72794d17b7477d4928be6fcb0f38769794ef62da965601ec5bc9c5e3decd87bb3579a1bdeb15b6";
const KEY_B: &str = "99c84d2dd7cb36e983ed86299e1da267ce52bc8b9d397f88ee36e9be0bbc6834d4536978c281ba3626d026bccd4de385cc61fd6589ea6de58dd1c2e0529a50f4";

#[test]
fn contact_card_round_trips_and_matches_independent_vector() {
    let a = key_from(1);
    assert_eq!(a.to_string(), KEY_A);
    // Expected values computed with an independent Python implementation.
    let named = format!("pathweft:contact/2/{KEY_A}/a5fe/alice");
    let plain = format!("pathweft:contact/2/{KEY_A}/0f53");
    let longest = format!("pathweft:contact/2/{KEY_A}/6b2c/{}", "x".repeat(32));
    let card = ContactCard::new(a, Some("alice".into())).unwrap();
    assert_eq!(card.to_string(), named);
    assert_eq!(ContactCard::parse(&named).unwrap(), card);
    assert_eq!(ContactCard::new(a, None).unwrap().to_string(), plain);
    assert_eq!(ContactCard::parse(&plain).unwrap().name, None);
    // The longest valid card (32-character name) is 185 characters and parses.
    assert_eq!(longest.len(), 185);
    assert_eq!(
        ContactCard::parse(&longest).unwrap().name.as_deref(),
        Some("x".repeat(32).as_str())
    );
}

#[test]
fn contact_card_rejects_hostile_or_damaged_input() {
    let good = format!("pathweft:contact/2/{KEY_A}/a5fe/alice");
    let upper = good.replace(KEY_A, &KEY_A.to_uppercase());
    let mut typo = KEY_A.to_owned();
    typo.replace_range(127.., "7");
    let typo = good.replace(KEY_A, &typo);
    let zero_key = format!("pathweft:contact/2/{}/0000", "0".repeat(128));
    let zero_enc = format!("pathweft:contact/2/{}{}/0000", "0".repeat(64), &KEY_A[64..]);
    let zero_sign = format!("pathweft:contact/2/{}{}/0000", &KEY_A[..64], "0".repeat(64));
    let short = format!("pathweft:contact/2/{}/a5fe", &KEY_A[..64]);
    let bad = [
        "",
        &good.replace("contact/2", "contact/3"), // version
        &upper,                                  // uppercase
        &typo,                                   // typo in key
        &good.replace("alice", "alicf"),         // name changed
        &format!("pathweft:contact/2/{KEY_A}/a5fe"), // name dropped
        &good.replace("alice", "al ice"),
        &format!("{good}/x"),
        &zero_key,
        &zero_enc,
        &zero_sign,
        &short, // an old-length (64 hex) key
        "pathweft:contact/2/0102/89cc",
    ];
    for text in bad {
        assert!(ContactCard::parse(text).is_err(), "accepted: {text}");
    }
    // Checksum covers the whole 64 bytes: the same X25519 half with another Ed25519 half fails.
    let other_sign = format!(
        "pathweft:contact/2/{}{}/a5fe/alice",
        &KEY_A[..64],
        &KEY_B[64..]
    );
    assert!(ContactCard::parse(&other_sign).is_err());
    // And the other way round: a key that differs only in its Ed25519 half gets another
    // checksum, so the checksum itself (not just the parser) covers the whole 64 bytes.
    let a = key_from(1);
    let a_other_sign: PublicKey = format!("{}{}", &KEY_A[..64], &KEY_B[64..]).parse().unwrap();
    assert_eq!(a.enc_bytes(), a_other_sign.enc_bytes());
    let checksum = |key: PublicKey| {
        let text = ContactCard::new(key, Some("alice".into()))
            .unwrap()
            .to_string();
        text.split('/').nth(3).unwrap().to_owned()
    };
    assert_ne!(checksum(a), checksum(a_other_sign));
    let long = format!("{good}{}", "x".repeat(MAX_CARD_CHARS_FOR_TEST));
    assert!(ContactCard::parse(&long).is_err());
    assert!(
        ContactCard::new(
            Identity::generate().unwrap().public_key(),
            Some("x".repeat(33))
        )
        .is_err()
    );
}

#[test]
fn version_1_cards_get_a_specific_message() {
    let old = format!(
        "pathweft:contact/1/{}/89cc/alice",
        "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20"
    );
    let err = ContactCard::parse(&old).unwrap_err().to_string();
    assert!(
        err.contains("version 1 cards are no longer accepted; ask the person for a new card"),
        "{err}"
    );
}

#[test]
fn old_64_hex_public_key_gets_the_migration_message() {
    let err = "0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20"
        .parse::<PublicKey>()
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("public keys are now 128 hex characters"),
        "{err}"
    );
}
const MAX_CARD_CHARS_FOR_TEST: usize = contact::MAX_CARD_CHARS;

#[test]
fn verification_code_is_symmetric_per_key_and_matches_independent_vector() {
    let a = key_from(1);
    let b = key_from(100);
    assert_eq!(b.to_string(), KEY_B);
    let code = verification_code(&a, &b).unwrap();
    assert_eq!(code, "97905 54661 04733 67533 76027 88163");
    assert_eq!(
        verification_code(&b, &a).unwrap(),
        code,
        "same on both devices"
    );
    assert!(verification_code(&a, &a).is_err());
    // Each half depends only on its own identity: changing b leaves a's half unchanged.
    let c = key_from(202);
    assert!(a < c, "a sorts first in both codes");
    let with_c = verification_code(&a, &c).unwrap();
    assert_eq!(with_c, "97905 54661 04733 66251 25169 32215");
    assert_eq!(
        &with_c[..17],
        &code[..17],
        "a sorts first in both, so its 15-digit half is identical"
    );
    assert_ne!(&with_c[18..], &code[18..]);
    // Domain separation: the code is not just the node ID's digits.
    assert!(
        !code
            .replace(' ', "")
            .contains(&a.node_id().to_string()[..6])
    );
}

#[test]
fn verification_code_changes_when_either_key_half_changes() {
    let a = key_from(1);
    let b = key_from(100);
    let code = verification_code(&a, &b).unwrap();
    // Same X25519 half as `b`, Ed25519 half taken from another identity (a valid point).
    let b_other_sign: PublicKey = format!("{}{}", &b.to_string()[..64], &a.to_string()[64..])
        .parse()
        .unwrap();
    assert_eq!(b.enc_bytes(), b_other_sign.enc_bytes());
    assert_ne!(verification_code(&a, &b_other_sign).unwrap(), code);
    // Same Ed25519 half, another X25519 half.
    let b_other_enc: PublicKey = format!("{}{}", &a.to_string()[..64], &b.to_string()[64..])
        .parse()
        .unwrap();
    assert_eq!(b.sign_bytes(), b_other_enc.sign_bytes());
    assert_ne!(verification_code(&a, &b_other_enc).unwrap(), code);
    // v2 differs from a v1-style code over the X25519 half alone (first digits of the old
    // single-key half for this X25519 key were 74921 58640 22491).
    assert!(!code.starts_with("74921"));
}

#[test]
fn hello_payload_round_trips_in_a_sealed_envelope_and_stays_small() {
    let a = Identity::generate().unwrap();
    let c = Identity::generate().unwrap();
    let hk = crate::ratchet::x25519_public_key(&random_secret());
    let payload = Payload::Hello {
        id: u64::MAX,
        hk_public: hk,
    };
    let json = serde_json::to_string(&payload).unwrap();
    assert_eq!(
        json,
        format!(
            r#"{{"kind":"hello","id":18446744073709551615,"hk_public":"{}"}}"#,
            hex::encode(hk)
        )
    );
    assert_eq!(serde_json::from_str::<Payload>(&json).unwrap(), payload);
    let packet = a.seal(c.public_key(), payload.clone()).unwrap();
    assert_eq!(c.open(a.public_key(), &packet).unwrap(), payload);
    // Maximum id: the whole envelope ciphertext stays far below every bound.
    assert!(packet.ciphertext.len() < 450, "{}", packet.ciphertext.len());
    assert!(payload.into_text().is_none());
}

#[test]
fn hello_payload_is_validated_and_parsed_strictly() {
    let hk = hex::encode([0xab_u8; 32]);
    let good = format!(r#"{{"kind":"hello","id":1,"hk_public":"{hk}"}}"#);
    assert!(serde_json::from_str::<Payload>(&good).is_ok());
    let zero_id = Payload::Hello {
        id: 0,
        hk_public: [0xab; 32],
    };
    let zero_key = Payload::Hello {
        id: 1,
        hk_public: [0; 32],
    };
    assert!(zero_id.validate().is_err());
    assert!(zero_key.validate().is_err());
    assert!(
        Payload::Hello {
            id: 1,
            hk_public: [0xab; 32]
        }
        .validate()
        .is_ok()
    );
    let a = Identity::generate().unwrap();
    let c = Identity::generate().unwrap();
    assert!(a.seal(c.public_key(), zero_id).is_err());
    let upper = hk.to_uppercase();
    let short = &hk[..62];
    let long = format!("{hk}00");
    let array = format!("{:?}", [0xab_u8; 32]);
    for bad in [
        format!(r#"{{"kind":"hello","id":1,"hk_public":"{upper}"}}"#),
        format!(r#"{{"kind":"hello","id":1,"hk_public":"{short}"}}"#),
        format!(r#"{{"kind":"hello","id":1,"hk_public":"{long}"}}"#),
        format!(r#"{{"kind":"hello","id":1,"hk_public":{array}}}"#),
        format!(r#"{{"kind":"hello","id":1,"hk_public":"{hk}","extra":1}}"#),
        format!(r#"{{"kind":"hello","hk_public":"{hk}"}}"#),
        format!(r#"{{"kind":"hello","id":-1,"hk_public":"{hk}"}}"#),
        format!(r#"{{"kind":"hello","id":"1","hk_public":"{hk}"}}"#),
        format!(r#"{{"kind":"hello","id":1.5,"hk_public":"{hk}"}}"#),
        r#"{"kind":"hello","id":1}"#.to_string(),
    ] {
        assert!(serde_json::from_str::<Payload>(&bad).is_err(), "{bad}");
    }
}

#[test]
fn random_secret_is_fresh_each_call() {
    assert_ne!(*random_secret(), *random_secret());
    assert_ne!(*random_secret(), [0_u8; 32]);
}

#[test]
fn session_reset_payload_round_trips_is_strict_and_validated() {
    let a = Identity::generate().unwrap();
    let c = Identity::generate().unwrap();
    let key = [0xcd_u8; 32];
    let payload = Payload::SessionReset {
        failed_ratchet_pub: key,
        reason: ResetReason::NoSession,
        hello_floor: u64::MAX,
    };
    let json = serde_json::to_string(&payload).unwrap();
    assert_eq!(
        json,
        format!(
            r#"{{"kind":"session_reset","failed_ratchet_pub":"{}","reason":"no_session","hello_floor":18446744073709551615}}"#,
            hex::encode(key)
        )
    );
    assert_eq!(serde_json::from_str::<Payload>(&json).unwrap(), payload);
    for (reason, name) in [
        (ResetReason::NoSession, "no_session"),
        (ResetReason::UnknownHello, "unknown_hello"),
        (ResetReason::Auth, "auth"),
        (ResetReason::SkipLimit, "skip_limit"),
        (ResetReason::Malformed, "malformed"),
    ] {
        assert_eq!(reason.name(), name);
        assert_eq!(serde_json::to_value(reason).unwrap(), name);
    }
    let packet = a.seal(c.public_key(), payload.clone()).unwrap();
    assert_eq!(c.open(a.public_key(), &packet).unwrap(), payload);
    assert!(packet.ciphertext.len() < 500, "{}", packet.ciphertext.len());
    assert!(payload.into_text().is_none());
    let hex = hex::encode(key);
    let zero = hex::encode([0_u8; 32]);
    for bad in [
        format!(
            r#"{{"kind":"session_reset","failed_ratchet_pub":"{hex}","reason":"other","hello_floor":1}}"#
        ),
        format!(
            r#"{{"kind":"session_reset","failed_ratchet_pub":"{}","reason":"auth","hello_floor":1}}"#,
            hex.to_uppercase()
        ),
        format!(
            r#"{{"kind":"session_reset","failed_ratchet_pub":"{}","reason":"auth","hello_floor":1}}"#,
            &hex[..62]
        ),
        format!(
            r#"{{"kind":"session_reset","failed_ratchet_pub":"{hex}","reason":"auth","hello_floor":1,"x":1}}"#
        ),
        format!(r#"{{"kind":"session_reset","failed_ratchet_pub":"{hex}","reason":"auth"}}"#),
        r#"{"kind":"session_reset","reason":"auth","hello_floor":1}"#.to_string(),
        format!(
            r#"{{"kind":"session_reset","failed_ratchet_pub":"{hex}","reason":"auth","hello_floor":-1}}"#
        ),
    ] {
        assert!(serde_json::from_str::<Payload>(&bad).is_err(), "{bad}");
    }
    // Parses but does not validate: an all-zero key, or a zero floor.
    let zero_key: Payload = serde_json::from_str(&format!(
        r#"{{"kind":"session_reset","failed_ratchet_pub":"{zero}","reason":"auth","hello_floor":1}}"#
    ))
    .unwrap();
    assert!(zero_key.validate().is_err());
    assert!(a.seal(c.public_key(), zero_key).is_err());
    let zero_floor = Payload::SessionReset {
        failed_ratchet_pub: key,
        reason: ResetReason::Auth,
        hello_floor: 0,
    };
    assert!(zero_floor.validate().is_err());
}

#[test]
fn a_sender_reads_its_own_stored_envelope_with_open_sent_and_nobody_else_does() {
    let a = Identity::generate().unwrap();
    let c = Identity::generate().unwrap();
    let other = Identity::generate().unwrap();
    let packet = message(&a, &c);
    let payload = a.open_sent(c.public_key(), &packet).unwrap();
    assert_eq!(
        payload,
        Payload::Text {
            sent_at_ms: 0,
            reply: None,
            text: "secret test text".into()
        }
    );
    // The recipient cannot use it the other way round, and a wrong recipient key fails.
    assert!(c.open_sent(a.public_key(), &packet).is_err());
    assert!(a.open_sent(other.public_key(), &packet).is_err());
    assert!(other.open_sent(c.public_key(), &packet).is_err());
    // `open` still refuses an envelope addressed elsewhere.
    assert!(a.open(c.public_key(), &packet).is_err());
}
