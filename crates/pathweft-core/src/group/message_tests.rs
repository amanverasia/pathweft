//! Group message wire format, signatures, commitment, membership views and retract authority.
use super::*;
use crate::{Identity, NodeId};

const GROUP: GroupId = [0x11; 32];
const SALT: [u8; 16] = [0x5a; 16];

fn identity(seed: u8) -> Identity {
    Identity::from_seed([seed; 32]).unwrap()
}

fn tip(byte: u8) -> LogTip {
    [byte; 8]
}

fn fp(byte: u8) -> MessageFingerprint {
    [byte; 16]
}

fn message(seq: u64, text: &str) -> GroupMessage {
    GroupMessage::sign(
        &identity(1),
        GROUP,
        seq,
        &[fp(1), fp(2)],
        &[tip(3), tip(4)],
        SALT,
        text,
    )
    .unwrap()
}

/// Header bytes built by hand, so rules the signer refuses can still be fed to the decoder.
struct Raw {
    version: u8,
    kind: u8,
    group: [u8; 32],
    author: [u8; 32],
    seq: u64,
    sent_at_ms: u64,
    seen: Vec<[u8; 16]>,
    tips: Vec<[u8; 8]>,
    body: [u8; 32],
}

impl Raw {
    fn message() -> Self {
        Self {
            version: MESSAGE_VERSION,
            kind: 1,
            group: GROUP,
            author: identity(1).id().0,
            seq: 1,
            sent_at_ms: 1,
            seen: vec![fp(1)],
            tips: vec![tip(3)],
            body: text_commitment(&SALT, b"hi"),
        }
    }

    fn retract() -> Self {
        Self {
            kind: 2,
            body: [9; 32],
            ..Self::message()
        }
    }

    fn header(&self) -> Vec<u8> {
        let mut bytes = vec![self.version, self.kind];
        bytes.extend_from_slice(&self.group);
        bytes.extend_from_slice(&self.author);
        bytes.extend_from_slice(&self.seq.to_be_bytes());
        bytes.extend_from_slice(&self.sent_at_ms.to_be_bytes());
        bytes.push(self.seen.len() as u8);
        for item in &self.seen {
            bytes.extend_from_slice(item);
        }
        bytes.push(self.tips.len() as u8);
        for item in &self.tips {
            bytes.extend_from_slice(item);
        }
        bytes.extend_from_slice(&self.body);
        bytes
    }

    /// Header, an unchecked signature, then the message payload.
    fn wire(&self, salt: [u8; 16], text: &[u8]) -> Vec<u8> {
        let mut bytes = self.header();
        bytes.extend_from_slice(&[0; 64]);
        bytes.extend_from_slice(&salt);
        bytes.extend_from_slice(&(text.len() as u16).to_be_bytes());
        bytes.extend_from_slice(text);
        bytes
    }

    fn signed(&self) -> Vec<u8> {
        let mut bytes = self.header();
        bytes.extend_from_slice(&[0; 64]);
        bytes
    }
}

fn msg(raw: &Raw) -> Result<GroupMessage, MessageError> {
    GroupMessage::decode(&raw.wire(SALT, b"hi"), GROUP)
}

#[test]
fn the_size_budget_matches_the_arithmetic_of_the_spec() {
    assert_eq!(
        MAX_HEADER_BYTES,
        1 + 1 + 32 + 32 + 8 + 8 + 1 + 4 * 16 + 1 + 8 * 8 + 32
    );
    assert_eq!(MAX_SIGNED_BYTES, 308);
    assert_eq!(MAX_MESSAGE_WIRE, 838);
    let text = "x".repeat(MAX_GROUP_TEXT_BYTES);
    let longest = GroupMessage::sign(
        &identity(1),
        GROUP,
        u64::MAX,
        &[fp(1), fp(2), fp(3), fp(4)],
        &[
            tip(1),
            tip(2),
            tip(3),
            tip(4),
            tip(5),
            tip(6),
            tip(7),
            tip(8),
        ],
        SALT,
        &text,
    )
    .unwrap();
    assert_eq!(longest.wire().len(), 838);
    assert_eq!(longest.stub().bytes().len(), 308);
    let retract = Retract::sign(
        &identity(1),
        GROUP,
        u64::MAX,
        &[fp(1), fp(2), fp(3), fp(4)],
        &[
            tip(1),
            tip(2),
            tip(3),
            tip(4),
            tip(5),
            tip(6),
            tip(7),
            tip(8),
        ],
        [7; 32],
    )
    .unwrap();
    assert_eq!(retract.wire().len(), 308);
}

#[test]
fn a_message_round_trips_and_exposes_every_field() {
    let signed = message(7, "hello, group");
    let decoded = GroupMessage::decode(signed.wire(), GROUP).unwrap();
    assert_eq!(decoded, signed);
    assert_eq!(decoded.author(), identity(1).id());
    assert_eq!(decoded.seq(), 7);
    assert_eq!(decoded.text(), "hello, group");
    assert_eq!(decoded.salt(), &SALT);
    let header = decoded.signed().header();
    assert_eq!(header.seen, vec![fp(1), fp(2)]);
    assert_eq!(header.log_tips, vec![tip(3), tip(4)]);
    assert_eq!(
        header.body,
        HeaderBody::Message {
            text_commit: text_commitment(&SALT, b"hello, group")
        }
    );
    assert_eq!(
        Item::decode(signed.wire(), GROUP).unwrap(),
        Item::Message(signed)
    );
}

#[test]
fn multibyte_text_and_the_512_byte_boundary() {
    let text = "é".repeat(256);
    assert_eq!(text.len(), 512);
    assert_eq!(message(1, &text).text(), text);
    assert_eq!(
        GroupMessage::sign(
            &identity(1),
            GROUP,
            1,
            &[],
            &[tip(1)],
            SALT,
            &format!("{text}a")
        )
        .unwrap_err(),
        MessageError::TextLength
    );
    assert_eq!(
        GroupMessage::sign(&identity(1), GROUP, 1, &[], &[tip(1)], SALT, "").unwrap_err(),
        MessageError::TextLength
    );
    // Control characters other than NUL are text.
    message(1, "line\nbreak\ttab\u{7}");
}

#[test]
fn the_id_covers_the_header_only_and_the_signature_is_over_the_header() {
    let first = message(1, "same header");
    let signed = first.signed();
    let mut header = signed.header_bytes().to_vec();
    let mut hash = sha2::Sha256::default();
    sha2::Digest::update(&mut hash, b"pathweft/group-msg-id/v2\0");
    sha2::Digest::update(&mut hash, &header);
    let expected: [u8; 32] = sha2::Digest::finalize(hash).into();
    assert_eq!(signed.id(), expected);
    assert_eq!(signed.fingerprint(), expected[..16]);
    assert!(signed.verify(&identity(1).public_key()));
    assert!(!signed.verify(&identity(2).public_key()));

    // A flipped signature bit keeps the ID and fails the check.
    let mut forged = first.wire().to_vec();
    forged[header.len()] ^= 1;
    let forged = GroupMessage::decode(&forged, GROUP).unwrap();
    assert_eq!(forged.id(), first.id());
    assert!(!forged.signed().verify(&identity(1).public_key()));

    // A flipped header bit changes the ID and fails the check.
    header[70] ^= 1;
    let mut tampered = first.wire().to_vec();
    tampered[..header.len()].copy_from_slice(&header);
    let tampered = GroupMessage::decode(&tampered, GROUP).unwrap();
    assert_ne!(tampered.id(), first.id());
    assert!(!tampered.signed().verify(&identity(1).public_key()));

    // Domain separation: the same header signed for another purpose does not verify.
    let other = identity(1)
        .sign(b"pathweft/group-event/v1", signed.header_bytes())
        .unwrap();
    let mut swapped = signed.clone();
    let start = swapped.bytes().len() - 64;
    let mut bytes = swapped.bytes().to_vec();
    bytes[start..].copy_from_slice(&other);
    swapped = Stub::decode(&bytes, GROUP).unwrap().signed().clone();
    assert!(!swapped.verify(&identity(1).public_key()));
}

#[test]
fn text_commitment_binds_the_salt_and_text() {
    let one = message(1, "yes");
    let other =
        GroupMessage::sign(&identity(1), GROUP, 1, &[], &[tip(1)], [0x5b; 16], "yes").unwrap();
    let HeaderBody::Message { text_commit: first } = one.signed().header().body else {
        unreachable!()
    };
    let HeaderBody::Message {
        text_commit: second,
    } = other.signed().header().body
    else {
        unreachable!()
    };
    assert_ne!(first, second, "a fresh salt hides short text");
    assert_eq!(first, text_commitment(&SALT, b"yes"));
    // Changing the text or the salt inside an otherwise valid wire breaks the commitment.
    let mut wire = one.wire().to_vec();
    *wire.last_mut().unwrap() ^= 1;
    assert_eq!(
        GroupMessage::decode(&wire, GROUP).unwrap_err(),
        MessageError::TextCommit
    );
    let mut wire = one.wire().to_vec();
    let salt_at = wire.len() - 3 - 2 - 16;
    wire[salt_at] ^= 1;
    assert_eq!(
        GroupMessage::decode(&wire, GROUP).unwrap_err(),
        MessageError::TextCommit
    );
}

#[test]
fn every_header_rule_refuses_with_its_own_error() {
    assert!(msg(&Raw::message()).is_ok());
    let cases: Vec<(Raw, MessageError)> = vec![
        (
            Raw {
                version: MESSAGE_VERSION + 1,
                ..Raw::message()
            },
            MessageError::Version,
        ),
        (
            Raw {
                version: 0,
                ..Raw::message()
            },
            MessageError::Version,
        ),
        (
            Raw {
                kind: 0,
                ..Raw::message()
            },
            MessageError::Kind,
        ),
        (
            Raw {
                kind: 3,
                ..Raw::message()
            },
            MessageError::Kind,
        ),
        (
            Raw {
                group: [0; 32],
                ..Raw::message()
            },
            MessageError::ZeroGroup,
        ),
        (
            Raw {
                group: [0x12; 32],
                ..Raw::message()
            },
            MessageError::WrongGroup,
        ),
        (
            Raw {
                author: [0; 32],
                ..Raw::message()
            },
            MessageError::ZeroAuthor,
        ),
        (
            Raw {
                seq: 0,
                ..Raw::message()
            },
            MessageError::ZeroSeq,
        ),
        (
            Raw {
                seen: vec![fp(1), fp(2), fp(3), fp(4), fp(5)],
                ..Raw::message()
            },
            MessageError::TooManySeen,
        ),
        (
            Raw {
                seen: vec![fp(2), fp(1)],
                ..Raw::message()
            },
            MessageError::SeenOrder,
        ),
        (
            Raw {
                seen: vec![fp(2), fp(2)],
                ..Raw::message()
            },
            MessageError::SeenOrder,
        ),
        (
            Raw {
                tips: vec![],
                ..Raw::message()
            },
            MessageError::LogTipCount,
        ),
        (
            Raw {
                tips: (1..=9).map(tip).collect(),
                ..Raw::message()
            },
            MessageError::LogTipCount,
        ),
        (
            Raw {
                tips: vec![tip(4), tip(3)],
                ..Raw::message()
            },
            MessageError::LogTipOrder,
        ),
        (
            Raw {
                tips: vec![tip(3), tip(3)],
                ..Raw::message()
            },
            MessageError::LogTipOrder,
        ),
    ];
    for (raw, expected) in cases {
        assert_eq!(msg(&raw).unwrap_err(), expected, "{expected}");
    }
    // The boundaries are accepted: four seen, eight tips.
    assert!(
        msg(&Raw {
            seen: vec![fp(1), fp(2), fp(3), fp(4)],
            tips: (1..=8).map(tip).collect(),
            ..Raw::message()
        })
        .is_ok()
    );
}

#[test]
fn every_message_payload_rule_refuses_with_its_own_error() {
    let raw = Raw::message();
    let decode = |wire: Vec<u8>| GroupMessage::decode(&wire, GROUP);
    // Text length 0 and 513.
    assert_eq!(
        decode(raw.wire(SALT, b"")).unwrap_err(),
        MessageError::TextLength
    );
    assert_eq!(
        decode(raw.wire(SALT, &[b'a'; 513])).unwrap_err(),
        MessageError::TextLength
    );
    // Invalid UTF-8 and NUL, each with a matching commitment so only the text rule fails.
    let bad = Raw {
        body: text_commitment(&SALT, &[0xff, 0xfe]),
        ..Raw::message()
    };
    assert_eq!(
        decode(bad.wire(SALT, &[0xff, 0xfe])).unwrap_err(),
        MessageError::TextUtf8
    );
    let nul = Raw {
        body: text_commitment(&SALT, b"a\0b"),
        ..Raw::message()
    };
    assert_eq!(
        decode(nul.wire(SALT, b"a\0b")).unwrap_err(),
        MessageError::TextNul
    );
    // Trailing bytes after the text.
    let mut trailing = raw.wire(SALT, b"hi");
    trailing.push(0);
    assert_eq!(decode(trailing).unwrap_err(), MessageError::TrailingBytes);
    // A commitment for other text.
    assert_eq!(
        decode(raw.wire(SALT, b"ho")).unwrap_err(),
        MessageError::TextCommit
    );
    assert_eq!(
        decode(raw.wire([0; 16], b"hi")).unwrap_err(),
        MessageError::TextCommit
    );
    // A retract is not a message, and the reverse.
    assert_eq!(
        GroupMessage::decode(&Raw::retract().signed(), GROUP).unwrap_err(),
        MessageError::WrongKind
    );
    assert_eq!(
        Retract::decode(&raw.wire(SALT, b"hi"), GROUP).unwrap_err(),
        MessageError::WrongKind
    );
    // Over the wire limit.
    assert_eq!(
        decode(vec![1; MAX_MESSAGE_WIRE + 1]).unwrap_err(),
        MessageError::Oversized
    );
}

#[test]
fn retract_and_stub_rules() {
    let retract = Raw::retract();
    assert!(Retract::decode(&retract.signed(), GROUP).is_ok());
    assert_eq!(
        Retract::decode(
            &Raw {
                body: [0; 32],
                ..Raw::retract()
            }
            .signed(),
            GROUP
        )
        .unwrap_err(),
        MessageError::ZeroTarget
    );
    let mut trailing = retract.signed();
    trailing.push(0);
    assert_eq!(
        Retract::decode(&trailing, GROUP).unwrap_err(),
        MessageError::TrailingBytes
    );
    // A retract with the payload of a message is a retract with trailing bytes.
    assert_eq!(
        Retract::decode(&Raw::retract().wire(SALT, b"hi"), GROUP).unwrap_err(),
        MessageError::TrailingBytes
    );
    // A stub is a message prefix with nothing after the signature.
    let signed = message(1, "text");
    let stub = Stub::decode(signed.stub().bytes(), GROUP).unwrap();
    assert_eq!(stub.id(), signed.id());
    assert_eq!(stub.bytes(), signed.stub().bytes());
    assert!(stub.signed().verify(&identity(1).public_key()));
    assert_eq!(
        Stub::decode(signed.wire(), GROUP).unwrap_err(),
        MessageError::TrailingBytes
    );
    assert_eq!(
        Stub::decode(&retract.signed(), GROUP).unwrap_err(),
        MessageError::WrongKind
    );
    assert_eq!(
        Stub::decode(signed.stub().bytes(), [0x12; 32]).unwrap_err(),
        MessageError::WrongGroup
    );
    assert_eq!(
        Item::decode(&[1, 9], GROUP).unwrap_err(),
        MessageError::TooShort
    );
}

#[test]
fn a_truncation_at_any_length_is_an_error_and_never_a_panic() {
    let signed = message(3, "truncate me");
    for length in 0..signed.wire().len() {
        assert!(
            GroupMessage::decode(&signed.wire()[..length], GROUP).is_err(),
            "{length}"
        );
        assert!(Item::decode(&signed.wire()[..length], GROUP).is_err());
    }
    let retract = Retract::sign(&identity(1), GROUP, 2, &[], &[tip(1)], [4; 32]).unwrap();
    for length in 0..retract.wire().len() {
        assert!(Retract::decode(&retract.wire()[..length], GROUP).is_err());
        assert!(Stub::decode(&retract.wire()[..length], GROUP).is_err());
    }
}

#[test]
fn the_signer_refuses_what_the_decoder_refuses() {
    let sign = |seq, seen: &[MessageFingerprint], tips: &[LogTip]| {
        GroupMessage::sign(&identity(1), GROUP, seq, seen, tips, SALT, "x")
    };
    assert_eq!(sign(0, &[], &[tip(1)]).unwrap_err(), MessageError::ZeroSeq);
    assert_eq!(sign(1, &[], &[]).unwrap_err(), MessageError::LogTipCount);
    assert_eq!(
        sign(1, &[fp(2), fp(1)], &[tip(1)]).unwrap_err(),
        MessageError::SeenOrder
    );
    assert_eq!(
        sign(1, &[], &[tip(2), tip(1)]).unwrap_err(),
        MessageError::LogTipOrder
    );
    assert_eq!(
        Retract::sign(&identity(1), GROUP, 1, &[], &[tip(1)], [0; 32]).unwrap_err(),
        MessageError::ZeroTarget
    );
    assert_eq!(
        GroupMessage::sign(&identity(1), [0; 32], 1, &[], &[tip(1)], SALT, "x").unwrap_err(),
        MessageError::ZeroGroup
    );
}

#[test]
fn peek_author_reads_the_fixed_offset() {
    let signed = message(1, "x");
    assert_eq!(peek_author(signed.wire()), Some(identity(1).id()));
    assert_eq!(peek_author(&signed.wire()[..65]), None);
}

/// Fixed vectors. The bytes are the output of this code; the ID, the commitment and the layout
/// were also computed by hand from the spec (see the work report).
#[test]
fn fixed_vectors() {
    let author = identity(1);
    assert_eq!(
        hex::encode(author.id().0),
        VECTOR_AUTHOR,
        "the vector author is the identity of seed [1; 32]"
    );
    let signed = GroupMessage::sign(
        &author,
        [0x11; 32],
        1,
        &[[0xaa; 16], [0xbb; 16]],
        &[[0x01; 8], [0x02; 8]],
        [0x5a; 16],
        "hello",
    )
    .unwrap();
    assert_eq!(
        hex::encode(signed.signed().header_bytes()),
        VECTOR_MESSAGE_HEADER
    );
    assert_eq!(
        hex::encode(text_commitment(&[0x5a; 16], b"hello")),
        VECTOR_TEXT_COMMIT
    );
    assert_eq!(hex::encode(signed.id()), VECTOR_MESSAGE_ID);
    assert_eq!(
        hex::encode(signed.signed().fingerprint()),
        VECTOR_MESSAGE_FP
    );
    assert_eq!(hex::encode(signed.wire()), VECTOR_MESSAGE_WIRE);
    assert_eq!(hex::encode(signed.stub().bytes()), VECTOR_MESSAGE_STUB);
    assert!(signed.signed().verify(&author.public_key()));

    let retract = Retract::sign(
        &author,
        [0x11; 32],
        2,
        &[[0xaa; 16]],
        &[[0x01; 8]],
        signed.id(),
    )
    .unwrap();
    assert_eq!(hex::encode(retract.id()), VECTOR_RETRACT_ID);
    assert_eq!(hex::encode(retract.wire()), VECTOR_RETRACT_WIRE);
    assert!(retract.signed().verify(&author.public_key()));
}

const VECTOR_AUTHOR: &str = "d2dc5b10acd63546664ad3b051966849e30b473f9f89913980b75165f9ef6e45";
const VECTOR_MESSAGE_HEADER: &str = "02011111111111111111111111111111111111111111111111111111111111111111d2dc5b10acd63546664ad3b051966849e30b473f9f89913980b75165f9ef6e450000000000000001000000000000000102aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaabbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb020101010101010101020202020202020215c7c6607d6c0ecfc219c5aa36c9fd68bd02afbf26bd645b996a42eaf068c331";
const VECTOR_TEXT_COMMIT: &str = "15c7c6607d6c0ecfc219c5aa36c9fd68bd02afbf26bd645b996a42eaf068c331";
const VECTOR_MESSAGE_ID: &str = "fed44599bd30980ef4ca612255fcd6eab0bc80e9e162c2316213b4d705690d9f";
const VECTOR_MESSAGE_FP: &str = "fed44599bd30980ef4ca612255fcd6ea";
const VECTOR_MESSAGE_WIRE: &str = "02011111111111111111111111111111111111111111111111111111111111111111d2dc5b10acd63546664ad3b051966849e30b473f9f89913980b75165f9ef6e450000000000000001000000000000000102aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaabbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb020101010101010101020202020202020215c7c6607d6c0ecfc219c5aa36c9fd68bd02afbf26bd645b996a42eaf068c331f83e160928045a8dec68aa2f717fd5d4b2a6d49a37694e0e87e599723d8f27b5122c28156c0eacb66d665669fd1fdf2f338120a1f6b9170f7c6e228e85990e0e5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a000568656c6c6f";
const VECTOR_MESSAGE_STUB: &str = "02011111111111111111111111111111111111111111111111111111111111111111d2dc5b10acd63546664ad3b051966849e30b473f9f89913980b75165f9ef6e450000000000000001000000000000000102aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaabbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb020101010101010101020202020202020215c7c6607d6c0ecfc219c5aa36c9fd68bd02afbf26bd645b996a42eaf068c331f83e160928045a8dec68aa2f717fd5d4b2a6d49a37694e0e87e599723d8f27b5122c28156c0eacb66d665669fd1fdf2f338120a1f6b9170f7c6e228e85990e0e";
const VECTOR_RETRACT_ID: &str = "3d7de7186c08edcfb9bc3c33bf5f4a78741300d02c84aaefb418c0d2ab38e638";
const VECTOR_RETRACT_WIRE: &str = "02021111111111111111111111111111111111111111111111111111111111111111d2dc5b10acd63546664ad3b051966849e30b473f9f89913980b75165f9ef6e450000000000000002000000000000000101aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa010101010101010101fed44599bd30980ef4ca612255fcd6eab0bc80e9e162c2316213b4d705690d9fdbfcf4334c13490a2fb3b68d029c74ffd31e32048075bd6c8b4bc136b397629fe1dd218fcfe5840f45ce212f77c47704004c9fb4ba672e663960b38175ed1a08";

// ---- membership views and retract authority ----

mod views {
    use super::*;
    use crate::group::{Event, EventBody, EventId, History, MembershipView, Resolver, ViewError};

    fn create(owner: &Identity) -> Event {
        Event::sign(
            owner,
            [0; 32],
            &[],
            EventBody::Create {
                name: "Test".into(),
                channel: "example.team".parse().unwrap(),
                creator_identity: owner.public_key(),
                nonce: [1; 16],
            },
        )
        .unwrap()
    }

    fn event(signer: &Identity, group: EventId, parents: &[&Event], body: EventBody) -> Event {
        let mut parents: Vec<EventId> = parents.iter().map(|event| event.id()).collect();
        parents.sort_unstable();
        Event::sign(signer, group, &parents, body).unwrap()
    }

    fn add(member: u8) -> EventBody {
        EventBody::Add {
            identity: identity(member).public_key(),
            replaces: None,
            label: format!("m{member}"),
        }
    }

    fn prefix(event: &Event) -> LogTip {
        event.id()[..8].try_into().unwrap()
    }

    fn view(events: &[Event], tips: &[LogTip]) -> Result<MembershipView, ViewError> {
        let group = events[0].id();
        History::new(events).view_at(group, tips, &mut Resolver::default())
    }

    fn ids(view: &MembershipView) -> Vec<NodeId> {
        view.members.keys().copied().collect()
    }

    #[test]
    fn the_view_follows_the_cited_events_through_add_remove_and_rejoin() {
        let (a, b) = (identity(1), identity(2));
        let root = create(&a);
        let group = root.id();
        let add_b = event(&a, group, &[&root], add(2));
        let remove_b = event(&a, group, &[&add_b], EventBody::Remove(b.id()));
        let readd_b = event(&a, group, &[&remove_b], add(2));
        let log = vec![
            root.clone(),
            add_b.clone(),
            remove_b.clone(),
            readd_b.clone(),
        ];
        let at = |event: &Event| view(&log, &[prefix(event)]).unwrap();
        assert_eq!(ids(&at(&root)), vec![a.id()]);
        let with_b = at(&add_b);
        assert_eq!(ids(&with_b).len(), 2);
        assert_eq!(with_b.key_of(b.id()), Some(b.public_key()));
        assert!(with_b.is_admin(a.id()) && !with_b.is_admin(b.id()));
        // Removed later: the older view still has them, the newer one does not.
        let after_removal = at(&remove_b);
        assert_eq!(ids(&after_removal), vec![a.id()]);
        assert_eq!(after_removal.key_of(b.id()), None);
        // Rejoined: a member again at the newest view.
        assert_eq!(ids(&at(&readd_b)).len(), 2);
    }

    #[test]
    fn concurrent_branches_are_all_part_of_the_view_only_when_cited() {
        let (a, b, c) = (identity(1), identity(2), identity(3));
        let root = create(&a);
        let group = root.id();
        let add_b = event(&a, group, &[&root], add(2));
        let add_c = event(&a, group, &[&root], add(3));
        let log = vec![root, add_b.clone(), add_c.clone()];
        let only_b = view(&log, &[prefix(&add_b)]).unwrap();
        assert!(only_b.members.contains_key(&b.id()) && !only_b.members.contains_key(&c.id()));
        let mut both = [prefix(&add_b), prefix(&add_c)];
        both.sort_unstable();
        let both = view(&log, &both).unwrap();
        assert_eq!(both.members.len(), 3);
        assert_eq!(both.tips.len(), 2);
    }

    #[test]
    fn unknown_and_missing_evidence_gives_no_view() {
        let a = identity(1);
        let root = create(&a);
        let group = root.id();
        let add_b = event(&a, group, &[&root], add(2));
        let add_c = event(&a, group, &[&add_b], add(3));
        // Unknown prefix.
        assert_eq!(
            view(std::slice::from_ref(&root), &[[9; 8]]).unwrap_err(),
            ViewError::UnknownTip([9; 8])
        );
        // The tip is held but its parent is not: incomplete ancestry, never a partial view.
        let missing = view(&[root.clone(), add_c.clone()], &[prefix(&add_c)]).unwrap_err();
        assert_eq!(missing, ViewError::MissingAncestry(vec![add_b.id()]));
        // The same, one level further down.
        let deeper = event(&a, group, &[&add_c], EventBody::Leave);
        let missing = view(&[root, add_c, deeper.clone()], &[prefix(&deeper)]).unwrap_err();
        assert_eq!(missing, ViewError::MissingAncestry(vec![add_b.id()]));
        assert_eq!(
            History::new([])
                .view_at([1; 32], &[], &mut Resolver::default())
                .unwrap_err(),
            ViewError::NoTips
        );
    }

    fn sent_tips(history: &History, group: EventId) -> Result<Vec<LogTip>, TipsError> {
        history.send_tips(group, &mut Resolver::default)
    }

    #[test]
    fn an_ambiguous_prefix_gives_no_view_and_defers_a_send() {
        let a = identity(1);
        let root = create(&a);
        let group = root.id();
        // With a one-byte comparison some two of these share their first byte.
        let mut events = vec![root.clone()];
        for member in 2..40_u8 {
            events.push(event(&a, group, &[&root], add(member)));
        }
        let history = History::new(&events).with_prefix_len(1);
        let mut count = std::collections::BTreeMap::<u8, usize>::new();
        for event in &events {
            *count.entry(event.id()[0]).or_default() += 1;
        }
        let shared = events
            .iter()
            .find(|event| count[&event.id()[0]] > 1)
            .expect("39 events share a first byte somewhere");
        assert_eq!(
            history
                .view_at(group, &[prefix(shared)], &mut Resolver::default())
                .unwrap_err(),
            ViewError::AmbiguousTip(prefix(shared))
        );
        // Every held event is a branch here (they all hang off the root), so more than eight are
        // open and the author defers before it ever looks at a prefix.
        assert!(matches!(
            sent_tips(&History::new(&events), group).unwrap_err(),
            TipsError::TooManyBranches(38)
        ));
    }

    #[test]
    fn a_send_names_every_open_branch_or_defers() {
        let a = identity(1);
        let root = create(&a);
        let group = root.id();
        assert_eq!(
            sent_tips(&History::new([]), group).unwrap_err(),
            TipsError::Empty
        );
        assert_eq!(
            sent_tips(&History::new([&root]), group).unwrap(),
            vec![prefix(&root)]
        );
        // Eight open branches are named, ascending.
        let branches: Vec<Event> = (2..10)
            .map(|m| event(&a, group, &[&root], add(m)))
            .collect();
        let mut all = vec![root.clone()];
        all.extend(branches.iter().cloned());
        let tips = sent_tips(&History::new(&all), group).unwrap();
        let mut expected: Vec<LogTip> = branches.iter().map(prefix).collect();
        expected.sort_unstable();
        assert_eq!(tips, expected);
        // A ninth is deferred, never truncated.
        all.push(event(&a, group, &[&root], add(10)));
        assert_eq!(
            sent_tips(&History::new(&all), group).unwrap_err(),
            TipsError::TooManyBranches(9)
        );
        // An event that joins them clears it: the frontier is the one joining event.
        let join = event(
            &a,
            group,
            &branches.iter().collect::<Vec<_>>(),
            EventBody::Promote(identity(2).id()),
        );
        let last = all.pop().unwrap();
        all.push(join.clone());
        let _ = last;
        assert_eq!(
            sent_tips(&History::new(&all), group).unwrap(),
            vec![prefix(&join)]
        );
    }

    #[test]
    fn retract_authority_for_authors_admins_and_strangers() {
        let (a, b, c) = (identity(1), identity(2), identity(3));
        let root = create(&a);
        let group = root.id();
        let add_b = event(&a, group, &[&root], add(2));
        let add_c = event(&a, group, &[&add_b], add(3));
        let log = vec![root, add_b, add_c.clone()];
        let view = view(&log, &[prefix(&add_c)]).unwrap();
        let outsider = identity(9).id();
        let allowed =
            |author: NodeId, target: Option<NodeId>| retract_authority(&view, author, target);
        // A member may retract their own message.
        assert_eq!(allowed(b.id(), Some(b.id())), RetractAuthority::Author);
        // An admin's own message is not "removed by an admin".
        assert_eq!(allowed(a.id(), Some(a.id())), RetractAuthority::Author);
        // An admin may retract anyone, known or not.
        assert_eq!(
            allowed(a.id(), Some(b.id())),
            RetractAuthority::Admin { by_admin: true }
        );
        assert_eq!(
            allowed(a.id(), None),
            RetractAuthority::Admin { by_admin: true }
        );
        // A plain member may not retract another's message, and must wait if it is unknown.
        assert_eq!(allowed(c.id(), Some(b.id())), RetractAuthority::Denied);
        assert_eq!(allowed(c.id(), None), RetractAuthority::NeedsTarget);
        // A non-member never may.
        assert_eq!(allowed(outsider, Some(outsider)), RetractAuthority::Denied);
        assert_eq!(allowed(outsider, None), RetractAuthority::Denied);
    }
}
