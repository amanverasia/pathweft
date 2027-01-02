//! Tests for the `Secure` payload, `Inner`, `seal_with_id`, `check_inner_id` and the ratchet
//! wrappers `start_session`, `accept_first_flight_for` and `session_ad`.
use super::*;
use crate::ratchet::{
    AD_BYTES, Header, Init, Session, accept_first_flight_for, derive_sk_initiator, session_ad,
    start_session, x25519_public_key,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

fn h32(label: &str) -> [u8; 32] {
    Sha256::digest(label.as_bytes()).into()
}

fn identity(n: u8) -> Identity {
    Identity::from_seed([n; 32]).unwrap()
}

/// The same identity with only the Ed25519 half replaced by another valid point.
fn with_other_signing_half(key: PublicKey, other: PublicKey) -> PublicKey {
    assert_ne!(key.sign_bytes(), other.sign_bytes());
    PublicKey::from_parts(key.enc_bytes(), other.sign_bytes())
}

struct Pair {
    a: Identity,
    b: Identity,
    hello_secret: [u8; 32],
}

impl Pair {
    fn new() -> Pair {
        Pair {
            a: identity(1),
            b: identity(2),
            hello_secret: h32("hello/b"),
        }
    }

    fn hello(&self) -> (u64, [u8; 32]) {
        (7, x25519_public_key(&self.hello_secret))
    }

    fn alice(&self, hello: bool) -> Session {
        start_session(
            &self.a,
            self.b.public_key(),
            hello.then(|| self.hello()),
            h32("ek/a"),
            h32("ratchet/a"),
        )
        .unwrap()
    }
}

fn inner(text: &str) -> Inner {
    Inner::Text {
        sent_at_ms: 0,
        id: Uuid::new_v4(),
        text: text.into(),
        reply: None,
    }
}

fn send(session: &Session, inner: &Inner) -> (Session, Payload) {
    let (next, header, ciphertext) = session.encrypt(&inner.to_bytes().unwrap()).unwrap();
    (next, Payload::secure(&header, &ciphertext))
}

// ---- Payload::Secure -------------------------------------------------------------------------

#[test]
fn secure_round_trips_through_json_and_the_envelope_for_both_first_flights() {
    for hello in [true, false] {
        let pair = Pair::new();
        let alice = pair.alice(hello);
        let message = inner("first flight text");
        let (alice, payload) = send(&alice, &message);
        let envelope = pair
            .a
            .seal_with_id(pair.b.public_key(), payload.clone(), message.id().unwrap())
            .unwrap();
        assert_eq!(envelope.id, message.id().unwrap());
        // Through JSON on the wire (the outer envelope's protected content is JSON as well).
        let text = serde_json::to_string(&payload).unwrap();
        assert!(text.contains("\"kind\":\"secure\""));
        let parsed: Payload = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, payload);
        // The responder opens the outer layer, decodes and accepts the first flight.
        let opened = pair.b.open(pair.a.public_key(), &envelope).unwrap();
        let (header, ciphertext) = opened.decode_secure().unwrap();
        let init = header.init.expect("first flight carries init");
        assert_eq!(init.hello_id, hello.then_some(7));
        let (bob, plaintext) = accept_first_flight_for(
            &pair.b,
            pair.a.public_key(),
            hello.then_some(pair.hello_secret),
            &header,
            &ciphertext,
            h32("fresh/b"),
        )
        .unwrap();
        let received = Inner::from_bytes(&plaintext).unwrap();
        assert_eq!(received, message);
        check_inner_id(&received).unwrap();
        // The reply comes back and clears the first-flight block on the initiator.
        let reply = inner("reply");
        let (_, reply_payload) = send(&bob, &reply);
        let (reply_header, reply_ct) = reply_payload.decode_secure().unwrap();
        assert!(reply_header.init.is_none());
        let (alice, plaintext) = alice
            .decrypt(&reply_header, &reply_ct, h32("fresh/a"))
            .unwrap();
        assert_eq!(Inner::from_bytes(&plaintext).unwrap(), reply);
        assert!(!alice.has_init());
    }
}

#[test]
fn wrappers_build_exactly_the_manual_construction() {
    let pair = Pair::new();
    for hello in [true, false] {
        let wrapped = pair.alice(hello);
        let ik_b_pub = pair.b.public_key().enc_bytes();
        let hello_pub = x25519_public_key(&pair.hello_secret);
        let sk = derive_sk_initiator(
            pair.a.x25519_secret(),
            &h32("ek/a"),
            &ik_b_pub,
            hello.then_some(hello_pub),
        )
        .unwrap();
        let manual = Session::init_alice(
            &sk,
            session_ad(&pair.a.public_key(), &pair.b.public_key()),
            if hello { hello_pub } else { ik_b_pub },
            h32("ratchet/a"),
            Some(Init {
                ek_pub: x25519_public_key(&h32("ek/a")),
                hello_id: hello.then_some(7),
            }),
        )
        .unwrap();
        assert_eq!(*wrapped.to_json(), *manual.to_json());
    }
}

#[test]
fn session_ad_is_initiator_then_responder_full_identities() {
    let (a, b) = (identity(1).public_key(), identity(2).public_key());
    let ad = session_ad(&a, &b);
    assert_eq!(ad.len(), AD_BYTES);
    assert_eq!(&ad[..64], &a.to_bytes());
    assert_eq!(&ad[64..], &b.to_bytes());
    assert_ne!(ad, session_ad(&b, &a));
}

#[test]
fn the_associated_data_binds_both_full_identities() {
    let pair = Pair::new();
    let other = identity(9).public_key();
    for hello in [true, false] {
        let alice = pair.alice(hello);
        let (_, payload) = send(&alice, &inner("bound"));
        let (header, ciphertext) = payload.decode_secure().unwrap();
        let accept = |me: &Identity, peer: PublicKey| {
            accept_first_flight_for(
                me,
                peer,
                hello.then_some(pair.hello_secret),
                &header,
                &ciphertext,
                h32("fresh/b"),
            )
        };
        // Control: the right identities work.
        assert!(accept(&pair.b, pair.a.public_key()).is_ok());
        // Only the Ed25519 half of the initiator's identity differs: the DH inputs are identical
        // (same X25519 half) so only the associated data can reject it.
        let forged_a = with_other_signing_half(pair.a.public_key(), other);
        assert_eq!(forged_a.enc_bytes(), pair.a.public_key().enc_bytes());
        assert_eq!(
            accept(&pair.b, forged_a).unwrap_err(),
            ratchet::RatchetError::Auth
        );
    }
    // The initiator was told a wrong Ed25519 half for the responder: the first flight carries
    // the wrong associated data and the true responder refuses it.
    let forged_b = with_other_signing_half(pair.b.public_key(), other);
    let alice = start_session(&pair.a, forged_b, None, h32("ek/a"), h32("ratchet/a")).unwrap();
    let (_, payload) = send(&alice, &inner("wrong responder identity"));
    let (header, ciphertext) = payload.decode_secure().unwrap();
    assert_eq!(
        accept_first_flight_for(
            &pair.b,
            pair.a.public_key(),
            None,
            &header,
            &ciphertext,
            h32("fresh/b")
        )
        .unwrap_err(),
        ratchet::RatchetError::Auth
    );
}

#[test]
fn start_session_refuses_self_and_a_zero_hello_id_and_a_missing_hello_secret() {
    let pair = Pair::new();
    assert!(start_session(&pair.a, pair.a.public_key(), None, h32("e"), h32("r")).is_err());
    assert!(
        start_session(
            &pair.a,
            pair.b.public_key(),
            Some((0, pair.hello().1)),
            h32("e"),
            h32("r")
        )
        .is_err()
    );
    let (_, payload) = send(&pair.alice(true), &inner("needs the hello secret"));
    let (header, ciphertext) = payload.decode_secure().unwrap();
    assert!(
        accept_first_flight_for(
            &pair.b,
            pair.a.public_key(),
            None,
            &header,
            &ciphertext,
            h32("f")
        )
        .is_err()
    );
    assert!(
        accept_first_flight_for(
            &pair.a,
            pair.a.public_key(),
            None,
            &header,
            &ciphertext,
            h32("f")
        )
        .is_err()
    );
}

fn valid_secure() -> (String, String) {
    let pair = Pair::new();
    let (_, payload) = send(&pair.alice(true), &inner("strict"));
    let Payload::Secure { header, ciphertext } = payload else {
        unreachable!()
    };
    (header, ciphertext)
}

fn secure_json(header: &str, ciphertext: &str) -> serde_json::Value {
    json!({"kind":"secure","header":header,"ciphertext":ciphertext})
}

fn parses_and_validates(value: &serde_json::Value) -> bool {
    serde_json::from_value::<Payload>(value.clone())
        .map(|payload| payload.validate().is_ok())
        .unwrap_or(false)
}

#[test]
fn secure_is_strict_about_alphabet_padding_length_and_fields() {
    let (header, ciphertext) = valid_secure();
    assert!(parses_and_validates(&secure_json(&header, &ciphertext)));
    // Unknown field, wrong or missing fields.
    let mut extra = secure_json(&header, &ciphertext);
    extra["extra"] = json!(1);
    assert!(!parses_and_validates(&extra));
    assert!(!parses_and_validates(
        &json!({"kind":"secure","header":header})
    ));
    // Padding, standard alphabet, whitespace and empty fields.
    assert!(!parses_and_validates(&secure_json(
        &format!("{header}="),
        &ciphertext
    )));
    assert!(!parses_and_validates(&secure_json(
        &header,
        &format!("{ciphertext}==")
    )));
    for bad in ["+", "/", " ", "\n"] {
        let mut text = ciphertext.clone();
        text.replace_range(4..5, bad);
        assert!(
            !parses_and_validates(&secure_json(&header, &text)),
            "{bad:?}"
        );
    }
    assert!(!parses_and_validates(&secure_json("", &ciphertext)));
    assert!(!parses_and_validates(&secure_json(&header, "")));
    assert!(!parses_and_validates(&secure_json(
        &format!(" {header}"),
        &ciphertext
    )));
    // Non-canonical trailing bits: the last character carries unused low bits.
    for payload_text in [&header, &ciphertext] {
        let last = payload_text.chars().last().unwrap();
        let alphabet: Vec<char> = ('A'..='Z')
            .chain('a'..='z')
            .chain('0'..='9')
            .chain(['-', '_'])
            .collect();
        let position = alphabet.iter().position(|c| *c == last).unwrap();
        let bits_unused = match payload_text.len() % 4 {
            2 => 4,
            3 => 2,
            _ => 0,
        };
        if bits_unused > 0 {
            let altered = alphabet[position ^ 1];
            let mut text = payload_text.clone();
            text.pop();
            text.push(altered);
            let value = if payload_text == &header {
                secure_json(&text, &ciphertext)
            } else {
                secure_json(&header, &text)
            };
            assert!(
                !parses_and_validates(&value),
                "non-canonical last character"
            );
        }
    }
}

#[test]
fn secure_header_must_parse_and_the_ciphertext_must_hold_a_tag() {
    let (header, ciphertext) = valid_secure();
    let header_bytes = URL_SAFE_NO_PAD.decode(&header).unwrap();
    assert_eq!(header_bytes.len(), 82, "a hello first flight header");
    let enc = |bytes: &[u8]| URL_SAFE_NO_PAD.encode(bytes);
    // Truncated, extended, bad init flag, bad hello flag.
    assert!(!parses_and_validates(&secure_json(
        &enc(&header_bytes[..81]),
        &ciphertext
    )));
    let mut longer = header_bytes.clone();
    longer.push(0);
    assert!(!parses_and_validates(&secure_json(
        &enc(&longer),
        &ciphertext
    )));
    let mut bad_flag = header_bytes.clone();
    bad_flag[40] = 2;
    assert!(!parses_and_validates(&secure_json(
        &enc(&bad_flag),
        &ciphertext
    )));
    let mut bad_hello_flag = header_bytes.clone();
    bad_hello_flag[73] = 2;
    assert!(!parses_and_validates(&secure_json(
        &enc(&bad_hello_flag),
        &ciphertext
    )));
    // Ciphertext: 15 bytes is too short, 16 is the smallest, the maximum is accepted, one more is not.
    let ok = |bytes: usize| parses_and_validates(&secure_json(&header, &enc(&vec![7; bytes])));
    assert!(!ok(15));
    assert!(ok(MIN_SECURE_CIPHERTEXT_BYTES));
    assert!(ok(MAX_SECURE_CIPHERTEXT_BYTES));
    assert!(!ok(MAX_SECURE_CIPHERTEXT_BYTES + 1));
    // A header without an init block is the shortest valid header (41 bytes).
    let plain = Header {
        ratchet_pub: [3; 32],
        pn: 1,
        n: 2,
        init: None,
    };
    assert_eq!(plain.to_bytes().len(), 41);
    assert!(parses_and_validates(&secure_json(
        &enc(&plain.to_bytes()),
        &ciphertext
    )));
}

#[test]
fn decode_secure_refuses_other_payloads_and_round_trips_a_header() {
    assert!(
        Payload::Text {
            sent_at_ms: 0,
            reply: None,
            text: "x".into()
        }
        .decode_secure()
        .is_err()
    );
    let header = Header {
        ratchet_pub: [9; 32],
        pn: 4,
        n: 5,
        init: Some(Init {
            ek_pub: [8; 32],
            hello_id: Some(u64::MAX),
        }),
    };
    let payload = Payload::secure(&header, &[1; 40]);
    payload.validate().unwrap();
    assert_eq!(payload.decode_secure().unwrap(), (header, vec![1; 40]));
}

#[test]
fn the_largest_text_with_the_largest_header_still_seals_and_opens() {
    let pair = Pair::new();
    let alice = pair.alice(true);
    // 512 control characters: the worst JSON expansion (six bytes each).
    let channel: AppChannel = format!("org.{}", "x".repeat(MAX_CHANNEL_BYTES - 4))
        .parse()
        .unwrap();
    let message = Inner::AppText {
        sent_at_ms: 0,
        id: Uuid::new_v4(),
        channel,
        text: "\u{1}".repeat(MAX_TEXT_BYTES),
    };
    let bytes = message.to_bytes().unwrap();
    assert!(
        bytes.len() > 3000 && bytes.len() <= MAX_INNER_BYTES,
        "{}",
        bytes.len()
    );
    let (_, payload) = send(&alice, &message);
    let envelope = pair
        .a
        .seal_with_id(pair.b.public_key(), payload, message.id().unwrap())
        .unwrap();
    assert!(envelope.ciphertext.len() <= MAX_CIPHERTEXT_BYTES);
    let opened = pair.b.open(pair.a.public_key(), &envelope).unwrap();
    let (header, ciphertext) = opened.decode_secure().unwrap();
    let (_, plaintext) = accept_first_flight_for(
        &pair.b,
        pair.a.public_key(),
        Some(pair.hello_secret),
        &header,
        &ciphertext,
        h32("fresh/b"),
    )
    .unwrap();
    assert_eq!(Inner::from_bytes(&plaintext).unwrap(), message);
    // The hard bound itself: a maximal ciphertext in a Secure payload seals into an envelope.
    let hard = Payload::secure(&header, &vec![1; MAX_SECURE_CIPHERTEXT_BYTES]);
    let envelope = pair
        .a
        .seal_with_id(pair.b.public_key(), hard, Uuid::new_v4())
        .unwrap();
    assert!(envelope.ciphertext.len() <= MAX_CIPHERTEXT_BYTES);
}

// ---- Inner -----------------------------------------------------------------------------------

#[test]
fn inner_is_strict_json_with_text_rules() {
    let id = Uuid::new_v4();
    let text = Inner::Text {
        sent_at_ms: 0,
        id,
        text: "hello".into(),
        reply: None,
    };
    let bytes = text.to_bytes().unwrap();
    assert_eq!(Inner::from_bytes(&bytes).unwrap(), text);
    assert_eq!(
        std::str::from_utf8(&bytes).unwrap(),
        format!(
            "{{\"id\":\"{id}\",\"kind\":\"text\",\"sent_at_ms\":0,\"text\":\"hello\",\"version\":{FORMAT}}}"
        )
    );
    let app = Inner::AppText {
        sent_at_ms: 0,
        id,
        channel: "org.example.chat".parse().unwrap(),
        text: "hi".into(),
    };
    assert_eq!(Inner::from_bytes(&app.to_bytes().unwrap()).unwrap(), app);
    let parse = |value: serde_json::Value| Inner::from_bytes(value.to_string().as_bytes());
    assert!(
        parse(json!({"version":FORMAT,"kind":"text","id":id,"text":"x","sent_at_ms":0})).is_ok()
    );
    // No version reads as older (0); any other version is a mismatch.
    assert!(matches!(
        parse(json!({"kind":"text","id":id,"text":"x","sent_at_ms":0})),
        Err(Error::FormatMismatch(0))
    ));
    assert!(matches!(
        parse(json!({"version":1,"kind":"text","id":id,"text":"x","sent_at_ms":0})),
        Err(Error::FormatMismatch(1))
    ));
    assert!(matches!(
        parse(json!({"version":FORMAT + 1,"kind":"text","id":id,"text":"x","sent_at_ms":0})),
        Err(Error::FormatMismatch(3))
    ));
    for bad in [
        json!({"version":FORMAT,"kind":"text","id":id,"text":"x","sent_at_ms":0,"extra":1}),
        json!({"version":FORMAT,"kind":"text","id":Uuid::nil(),"text":"x","sent_at_ms":0}),
        json!({"version":FORMAT,"kind":"text","id":id,"text":"","sent_at_ms":0}),
        json!({"version":FORMAT,"kind":"text","id":id,"text":"x".repeat(MAX_TEXT_BYTES + 1),"sent_at_ms":0}),
        json!({"version":FORMAT,"kind":"text","id":id,"sent_at_ms":0}),
        json!({"version":FORMAT,"kind":"text","id":id,"text":"x"}),
        json!({"version":FORMAT,"kind":"app_text","id":id,"text":"x","sent_at_ms":0}),
        json!({"version":FORMAT,"kind":"app_text","id":id,"channel":"Bad","text":"x","sent_at_ms":0}),
        json!({"version":FORMAT,"kind":"receipt","id":id,"text":"x"}),
        json!({"version":FORMAT,"id":id,"text":"x","sent_at_ms":0}),
        json!({"version":"2","kind":"text","id":id,"text":"x","sent_at_ms":0}),
    ] {
        assert!(parse(bad.clone()).is_err(), "{bad}");
    }
    assert!(Inner::from_bytes(b"not json").is_err());
    assert!(Inner::from_bytes(&vec![b' '; MAX_INNER_BYTES + 1]).is_err());
    // to_bytes refuses what from_bytes would refuse.
    assert!(
        Inner::Text {
            sent_at_ms: 0,
            id: Uuid::nil(),
            text: "x".into(),
            reply: None,
        }
        .to_bytes()
        .is_err()
    );
    assert!(
        Inner::Text {
            sent_at_ms: 0,
            id,
            text: String::new(),
            reply: None,
        }
        .to_bytes()
        .is_err()
    );
    assert!(
        Inner::Text {
            sent_at_ms: 0,
            id,
            text: "x".repeat(MAX_TEXT_BYTES + 1),
            reply: None,
        }
        .to_bytes()
        .is_err()
    );
}

#[test]
fn inner_converts_to_and_from_text_payloads_only() {
    let id = Uuid::new_v4();
    let text = Payload::Text {
        sent_at_ms: 0,
        reply: None,
        text: "a".into(),
    };
    let app = Payload::AppText {
        sent_at_ms: 0,
        channel: "org.example.chat".parse().unwrap(),
        text: "b".into(),
    };
    for payload in [text, app] {
        let inner = Inner::from_payload(id, &payload).unwrap();
        assert_eq!(inner.id(), Some(id));
        assert_eq!(inner.into_payload(), Some((id, payload)));
    }
    for other in [
        Payload::Receipt { message_id: id },
        Payload::ReceiptRequest { message_id: id },
        Payload::Hello {
            id: 1,
            hk_public: [1; 32],
        },
        Payload::secure(
            &Header {
                ratchet_pub: [1; 32],
                pn: 0,
                n: 0,
                init: None,
            },
            &[0; 16],
        ),
    ] {
        assert!(Inner::from_payload(id, &other).is_none());
    }
}

#[test]
fn check_inner_id_no_longer_ties_the_inner_id_to_the_envelope_but_refuses_nil() {
    // Slice 4a: the inner id is the message id; the outer envelope id is transport only.
    let message = inner("id check");
    assert!(check_inner_id(&message).is_ok());
    for nil in [
        Inner::Text {
            sent_at_ms: 0,
            id: Uuid::nil(),
            text: "x".into(),
            reply: None,
        },
        Inner::Receipt {
            message_id: Uuid::nil(),
        },
        Inner::ReceiptRequest {
            message_id: Uuid::nil(),
        },
    ] {
        assert!(matches!(
            check_inner_id(&nil),
            Err(Error::InvalidEnvelope("nil message id"))
        ));
    }
}

#[test]
fn a_secure_text_may_travel_under_an_envelope_id_that_is_not_its_inner_id() {
    let pair = Pair::new();
    let alice = pair.alice(true);
    let message = inner("re-sent under a new envelope");
    let (_, payload) = send(&alice, &message);
    let envelope = pair
        .a
        .seal_with_id(pair.b.public_key(), payload, Uuid::new_v4())
        .unwrap();
    assert_ne!(Some(envelope.id), message.id());
    let opened = pair.b.open(pair.a.public_key(), &envelope).unwrap();
    let (header, ciphertext) = opened.decode_secure().unwrap();
    let (_, plaintext) = accept_first_flight_for(
        &pair.b,
        pair.a.public_key(),
        Some(pair.hello_secret),
        &header,
        &ciphertext,
        h32("fresh/b"),
    )
    .unwrap();
    let received = Inner::from_bytes(&plaintext).unwrap();
    assert_eq!(received, message);
    check_inner_id(&received).unwrap();
}

#[test]
fn receipts_and_requests_are_strict_inner_messages_without_an_id_of_their_own() {
    let id = Uuid::new_v4();
    for inner in [
        Inner::Receipt { message_id: id },
        Inner::ReceiptRequest { message_id: id },
    ] {
        assert_eq!(inner.id(), None);
        assert_eq!(inner.target(), Some(id));
        assert_eq!(inner.clone().into_payload(), None);
        let bytes = inner.to_bytes().unwrap();
        assert_eq!(Inner::from_bytes(&bytes).unwrap(), inner);
        // The outer envelope id of a receipt is free: nothing to match.
        assert!(check_inner_id(&inner).is_ok());
    }
    assert_eq!(
        std::str::from_utf8(&Inner::Receipt { message_id: id }.to_bytes().unwrap()).unwrap(),
        format!("{{\"kind\":\"receipt\",\"message_id\":\"{id}\",\"version\":{FORMAT}}}")
    );
    let parse = |value: serde_json::Value| Inner::from_bytes(value.to_string().as_bytes());
    for kind in ["receipt", "receipt_request"] {
        assert!(parse(json!({"version":FORMAT,"kind":kind,"message_id":id})).is_ok());
        for bad in [
            json!({"version":FORMAT,"kind":kind,"message_id":Uuid::nil()}),
            json!({"version":FORMAT,"kind":kind}),
            json!({"version":FORMAT,"kind":kind,"message_id":"not a uuid"}),
            json!({"version":FORMAT,"kind":kind,"message_id":id,"id":id}),
            json!({"version":FORMAT,"kind":kind,"message_id":id,"text":"x"}),
            json!({"version":FORMAT,"kind":kind,"message_id":id,"extra":1}),
        ] {
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
    }
    assert!(
        Inner::Receipt {
            message_id: Uuid::nil()
        }
        .to_bytes()
        .is_err()
    );
    assert!(
        Inner::ReceiptRequest {
            message_id: Uuid::nil()
        }
        .to_bytes()
        .is_err()
    );
    // A text still has an id and no target.
    let text = inner("with an id");
    assert!(text.id().is_some() && text.target().is_none());
    assert!(check_inner_id(&text).is_ok());
}

#[test]
fn session_ack_is_a_strict_payload_free_inner_message() {
    let ack = Inner::SessionAck {};
    assert_eq!(ack.id(), None);
    assert_eq!(ack.target(), None);
    assert_eq!(ack.clone().into_payload(), None);
    assert!(check_inner_id(&ack).is_ok());
    let bytes = ack.to_bytes().unwrap();
    let expected = format!("{{\"kind\":\"session_ack\",\"version\":{FORMAT}}}");
    assert_eq!(std::str::from_utf8(&bytes).unwrap(), expected);
    assert_eq!(Inner::from_bytes(&bytes).unwrap(), Inner::SessionAck {});
    let parse = |value: serde_json::Value| Inner::from_bytes(value.to_string().as_bytes());
    for bad in [
        json!({"version":FORMAT,"kind":"session_ack","id":Uuid::new_v4()}),
        json!({"version":FORMAT,"kind":"session_ack","message_id":Uuid::new_v4()}),
        json!({"version":FORMAT,"kind":"session_ack","extra":1}),
    ] {
        assert!(parse(bad.clone()).is_err(), "{bad}");
    }
}

#[test]
fn internet_offer_is_secure_only_bounded_and_unknown_to_older_versions() {
    let record = format!("pathweft:internet-descriptor/1/{}", "A".repeat(64));
    let id = Uuid::new_v4();
    let offer = Inner::InternetOffer {
        id,
        record: record.clone(),
        answer: false,
    };
    assert_eq!(offer.id(), Some(id));
    assert_eq!(offer.target(), None);
    // Secure only: no plaintext payload form in either direction.
    assert_eq!(offer.clone().into_payload(), None);
    let bytes = offer.to_bytes().unwrap();
    assert_eq!(Inner::from_bytes(&bytes).unwrap(), offer);
    // Bounds: nil id, empty, oversize and a foreign prefix are refused.
    for bad in [
        Inner::InternetOffer {
            id: Uuid::nil(),
            record: record.clone(),
            answer: false,
        },
        Inner::InternetOffer {
            id,
            record: String::new(),
            answer: false,
        },
        Inner::InternetOffer {
            id,
            record: format!("pathweft:internet-descriptor/1/{}", "A".repeat(2135)),
            answer: false,
        },
        Inner::InternetOffer {
            id,
            record: "pwd1.AAAA".into(),
            answer: true,
        },
    ] {
        assert!(bad.validate().is_err(), "{bad:?}");
        assert!(bad.to_bytes().is_err(), "{bad:?}");
    }
    // The bound is the encoded text length: a record of exactly
    // MAX_INTERNET_OFFER_RECORD_BYTES characters is still accepted.
    use crate::secure::MAX_INTERNET_OFFER_RECORD_BYTES;
    let max_record = format!(
        "pathweft:internet-descriptor/1/{}",
        "A".repeat(MAX_INTERNET_OFFER_RECORD_BYTES - 31)
    );
    assert_eq!(max_record.len(), MAX_INTERNET_OFFER_RECORD_BYTES);
    let at_most = Inner::InternetOffer {
        id,
        record: max_record,
        answer: false,
    };
    assert!(at_most.validate().is_ok());
    // An extra field is refused (deny_unknown_fields on the tagged enum).
    let mut value: serde_json::Value = serde_json::to_value(&offer).unwrap();
    value["extra"] = json!(1);
    assert!(Inner::from_bytes(value.to_string().as_bytes()).is_err());
    // An older receiver (the inner kinds up to 0.3.14, mirrored here) cannot
    // parse this kind at all: its parse fails, which the node treats as
    // malformed with no reset and no receipt.
    #[derive(Deserialize)]
    #[allow(dead_code)]
    #[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
    enum OldInner {
        Text { id: Uuid, text: String },
        Receipt { message_id: Uuid },
        ReceiptRequest { message_id: Uuid },
        SessionAck {},
    }
    assert!(serde_json::from_slice::<OldInner>(&bytes).is_err());
}

// ---- replies and reactions (0.3.23, step R1) ---------------------------------------------------

#[test]
fn a_full_size_text_with_a_reply_grows_by_exactly_the_reply_link() {
    let (id, to) = (Uuid::new_v4(), Uuid::new_v4());
    let text = "a".repeat(MAX_TEXT_BYTES);
    let plain = Inner::Text {
        sent_at_ms: 0,
        id,
        text: text.clone(),
        reply: None,
    };
    let replied = Inner::Text {
        sent_at_ms: 0,
        id,
        text,
        reply: Some(ReplyRef { to, mine: true }),
    };
    let (plain_bytes, replied_bytes) = (plain.to_bytes().unwrap(), replied.to_bytes().unwrap());
    // The reply adds exactly `,"reply":{"to":"<uuid>","mine":true}` and nothing else, and a
    // full-size text still fits the inner bound the ratchet checks before sealing.
    let fragment = format!(",\"reply\":{{\"to\":\"{to}\",\"mine\":true}}");
    assert_eq!(
        replied_bytes.len() - plain_bytes.len(),
        fragment.len(),
        "the reply link costs its exact JSON"
    );
    assert!(replied_bytes.len() <= MAX_INNER_BYTES);
    assert_eq!(Inner::from_bytes(&replied_bytes).unwrap(), replied);
}

#[test]
fn replies_and_reactions_round_trip() {
    let (id, to) = (Uuid::new_v4(), Uuid::new_v4());

    // A text without a reply is byte-for-byte the 0.3.22 form (no `reply` key at all).
    let plain = Inner::Text {
        sent_at_ms: 0,
        id,
        text: "hello".into(),
        reply: None,
    };
    assert_eq!(
        std::str::from_utf8(&plain.to_bytes().unwrap()).unwrap(),
        format!(
            "{{\"id\":\"{id}\",\"kind\":\"text\",\"sent_at_ms\":0,\"text\":\"hello\",\"version\":{FORMAT}}}"
        )
    );

    // A reply names only the original's id and whose it was.
    let reply = Inner::Text {
        sent_at_ms: 0,
        id,
        text: "answer".into(),
        reply: Some(ReplyRef { to, mine: true }),
    };
    let bytes = reply.to_bytes().unwrap();
    assert_eq!(Inner::from_bytes(&bytes).unwrap(), reply);
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["reply"], json!({"to": to, "mine": true}));
    assert_eq!(reply.id(), Some(id));
    // A reply to the nil id, or with an extra field, is refused.
    assert!(
        Inner::Text {
            sent_at_ms: 0,
            id,
            text: "x".into(),
            reply: Some(ReplyRef {
                to: Uuid::nil(),
                mine: false
            }),
        }
        .to_bytes()
        .is_err()
    );
    let mut bad = value.clone();
    bad["reply"]["extra"] = json!(1);
    assert!(Inner::from_bytes(bad.to_string().as_bytes()).is_err());

    // Reactions: emoji is a number 0..=6 (0 removes), `n` counts the reactor's changes.
    for emoji in 0..=6u8 {
        let reaction = Inner::Reaction {
            id,
            to,
            mine: false,
            emoji,
            n: 3,
        };
        assert_eq!(
            Inner::from_bytes(&reaction.to_bytes().unwrap()).unwrap(),
            reaction
        );
        assert_eq!(reaction.id(), Some(id));
        assert_eq!(reaction.target(), None);
        assert_eq!(reaction.clone().into_payload(), None);
    }
    for bad in [
        Inner::Reaction {
            id: Uuid::nil(),
            to,
            mine: false,
            emoji: 1,
            n: 1,
        },
        Inner::Reaction {
            id,
            to: Uuid::nil(),
            mine: false,
            emoji: 1,
            n: 1,
        },
        Inner::Reaction {
            id,
            to,
            mine: false,
            emoji: 7,
            n: 1,
        },
    ] {
        assert!(bad.to_bytes().is_err());
    }

    // A group reaction names the signed message by its 32-byte id (hex, never zero).
    let target = [7u8; 32];
    let group_reaction = Inner::GroupReaction {
        id,
        group_id: identity(3).id(),
        to: target,
        emoji: 6,
        n: 1,
    };
    let bytes = group_reaction.to_bytes().unwrap();
    assert_eq!(Inner::from_bytes(&bytes).unwrap(), group_reaction);
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["kind"], "group_reaction");
    assert_eq!(value["group_id"], identity(3).id().to_string());
    assert_eq!(value["to"], hex::encode(target));
    for bad in [
        Inner::GroupReaction {
            id,
            group_id: identity(3).id(),
            to: [0; 32],
            emoji: 1,
            n: 1,
        },
        Inner::GroupReaction {
            id,
            group_id: identity(3).id(),
            to: target,
            emoji: 7,
            n: 1,
        },
        Inner::GroupReaction {
            id: Uuid::nil(),
            group_id: identity(3).id(),
            to: target,
            emoji: 1,
            n: 1,
        },
    ] {
        assert!(bad.to_bytes().is_err());
    }
}

// ---- seal_with_id ----------------------------------------------------------------------------

#[test]
fn seal_with_id_uses_the_given_id_and_refuses_nil() {
    let (a, b) = (identity(1), identity(2));
    let id = Uuid::new_v4();
    let payload = Payload::Text {
        sent_at_ms: 0,
        reply: None,
        text: "named".into(),
    };
    let envelope = a.seal_with_id(b.public_key(), payload.clone(), id).unwrap();
    assert_eq!(envelope.id, id);
    assert_eq!(b.open(a.public_key(), &envelope).unwrap(), payload);
    assert!(matches!(
        a.seal_with_id(b.public_key(), payload.clone(), Uuid::nil()),
        Err(Error::InvalidEnvelope("nil message id"))
    ));
    // `seal` still picks a fresh non-nil id every time.
    let first = a.seal(b.public_key(), payload.clone()).unwrap();
    let second = a.seal(b.public_key(), payload).unwrap();
    assert!(!first.id.is_nil() && first.id != second.id);
    // The id is authenticated: an envelope with a swapped outer id no longer opens.
    let mut swapped = envelope.clone();
    swapped.id = Uuid::new_v4();
    assert!(b.open(a.public_key(), &swapped).is_err());
}

// ---- PageAsk ahead flag (E-148 V5, D-152) ------------------------------------------------

#[test]
fn page_ask_ahead_wire_is_optional_and_needs_a_label() {
    let label = crate::PageLabel::parse("menu").unwrap();
    let ahead = Inner::PageAsk {
        label: Some(label.clone()),
        have: Some(42),
        ahead: true,
    };
    let bytes = ahead.to_bytes().unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["kind"], "page_ask");
    assert_eq!(value["version"], FORMAT);
    assert_eq!(value["label"], "menu");
    assert_eq!(value["have"], 42);
    assert_eq!(value["ahead"], true);
    assert_eq!(Inner::from_bytes(&bytes).unwrap(), ahead);
    // A false flag is left out of the wire bytes, and an older ask without it reads as false.
    let plain = Inner::PageAsk {
        label: Some(label.clone()),
        have: Some(42),
        ahead: false,
    };
    let plain_bytes = plain.to_bytes().unwrap();
    let plain_value: serde_json::Value = serde_json::from_slice(&plain_bytes).unwrap();
    assert!(plain_value.get("ahead").is_none());
    let legacy = serde_json::to_vec(&json!({
        "version": FORMAT, "kind": "page_ask", "label": "menu", "have": 42
    }))
    .unwrap();
    assert_eq!(Inner::from_bytes(&legacy).unwrap(), plain);
    // Ahead without a label is refused both when sending and when parsing.
    let no_label = Inner::PageAsk {
        label: None,
        have: None,
        ahead: true,
    };
    assert!(no_label.to_bytes().is_err());
    let bad = serde_json::to_vec(&json!({
        "version": FORMAT, "kind": "page_ask", "ahead": true
    }))
    .unwrap();
    assert!(Inner::from_bytes(&bad).is_err());
    // Label and have still go together with the flag.
    let missing_have = serde_json::to_vec(&json!({
        "version": FORMAT, "kind": "page_ask", "label": "menu", "ahead": true
    }))
    .unwrap();
    assert!(Inner::from_bytes(&missing_have).is_err());
    let list_only_ahead = serde_json::to_vec(&json!({
        "version": FORMAT, "kind": "page_ask", "ahead": true, "have": 0
    }))
    .unwrap();
    assert!(Inner::from_bytes(&list_only_ahead).is_err());
}
