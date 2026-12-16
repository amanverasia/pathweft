use super::*;
use crate::{ContactCard, Identity};

const PUB: u64 = 1_000_000;
const DAY: u64 = 24 * 3600 * 1000;

fn key(n: u8) -> SigningKey {
    SigningKey::from_seed([n; 32]).unwrap()
}

fn feed_key(n: u8) -> FeedPublicKey {
    FeedPublicKey::from_bytes(key(n).public_bytes())
}

fn signed(k: &SigningKey, number: u64, kind: FeedPostKind, target: u64, text: &str) -> Vec<u8> {
    FeedPost::sign(k, number, kind, target, PUB, PUB + DAY, text)
        .unwrap()
        .bytes
}

fn sample(k: &SigningKey) -> Vec<u8> {
    signed(k, 1, FeedPostKind::Post, 0, "hello")
}

/// Build bytes with arbitrary fields, signed by `k`, skipping the builder's rules.
fn forged(
    k: &SigningKey,
    number: u64,
    kind: u8,
    target: u64,
    published: u64,
    expires: u64,
    text: &[u8],
) -> Vec<u8> {
    encode_signed(k, number, kind, target, published, expires, text).unwrap()
}

fn expect_invalid(bytes: &[u8], needle: &str) {
    match FeedPost::decode_verified(bytes) {
        Err(Error::InvalidFeed(msg)) => {
            assert!(msg.contains(needle), "expected '{needle}', got '{msg}'")
        }
        other => panic!("expected rejection containing '{needle}', got {other:?}"),
    }
}

#[test]
fn valid_round_trip_for_each_kind() {
    let k = key(1);
    let post = FeedPost::sign(&k, 1, FeedPostKind::Post, 0, PUB, PUB + DAY, "hello").unwrap();
    assert_eq!(FeedPost::decode_verified(&post.bytes).unwrap(), post);
    assert_eq!(post.text, "hello");
    assert_eq!(post.lifetime_ms(), DAY);
    assert_eq!(post.bytes.len(), HEADER_BYTES + 5 + SIGNATURE_BYTES);

    let correction =
        FeedPost::sign(&k, 2, FeedPostKind::Correction, 1, PUB, PUB + DAY, "fixed").unwrap();
    assert_eq!(
        FeedPost::decode_verified(&correction.bytes).unwrap(),
        correction
    );
    assert_eq!(correction.kind, FeedPostKind::Correction);
    assert_eq!(correction.target, 1);

    let retraction =
        FeedPost::sign(&k, 3, FeedPostKind::Retraction, 1, PUB, PUB + DAY, "").unwrap();
    assert_eq!(
        FeedPost::decode_verified(&retraction.bytes).unwrap(),
        retraction
    );
    assert!(retraction.text.is_empty());
}

#[test]
fn every_byte_flip_in_the_signed_post_fails() {
    // Named fields from the spec table; each byte of each field is flipped.
    let k = key(1);
    let bytes = sample(&k);
    let len = bytes.len();
    let fields: [(&str, usize, usize); 10] = [
        ("version", 0, 1),
        ("feed key", 1, 32),
        ("number", 33, 8),
        ("kind", 41, 1),
        ("target", 42, 8),
        ("published_ms", 50, 8),
        ("expires_ms", 58, 8),
        ("text length", 66, 2),
        ("text", 68, len - 68 - SIGNATURE_BYTES),
        ("signature", len - SIGNATURE_BYTES, SIGNATURE_BYTES),
    ];
    for (name, start, size) in fields {
        assert!(size > 0, "{name} must not be empty in the sample");
        for i in start..start + size {
            let mut mutated = bytes.clone();
            mutated[i] ^= 0xFF;
            assert!(
                FeedPost::decode_verified(&mutated).is_err(),
                "flip in {name} at byte {i} was accepted"
            );
        }
    }
    // Also flip a single bit everywhere, which covers any field not listed above.
    for i in 0..len {
        let mut mutated = bytes.clone();
        mutated[i] ^= 0x01;
        assert!(FeedPost::decode_verified(&mutated).is_err(), "byte {i}");
    }
}

#[test]
fn wrong_feed_key_fails_verification() {
    let mut bytes = sample(&key(1));
    bytes[1..33].copy_from_slice(&key(2).public_bytes());
    expect_invalid(&bytes, "signature");
}

#[test]
fn rule_valid_field_change_fails_signature_not_rules() {
    // Correction 3 targets 1; changing the target to 2 keeps every structural
    // rule true (2 < 3), so only the signature can catch it.
    let k = key(1);
    let mut bytes = signed(&k, 3, FeedPostKind::Correction, 1, "x");
    bytes[49] ^= 0x03;
    expect_invalid(&bytes, "signature does not verify");
}

#[test]
fn truncation_and_trailing_bytes_fail() {
    let bytes = sample(&key(1));
    expect_invalid(&bytes[..bytes.len() - 1], "truncated");
    expect_invalid(&bytes[..HEADER_BYTES], "truncated");
    expect_invalid(&[], "truncated");
    let mut trailing = bytes.clone();
    trailing.push(0);
    expect_invalid(&trailing, "trailing");
}

#[test]
fn oversized_post_and_text_fail() {
    let k = key(1);
    let text = "a".repeat(MAX_FEED_TEXT_BYTES + 1);
    assert!(FeedPost::sign(&k, 1, FeedPostKind::Post, 0, PUB, PUB + DAY, &text).is_err());
    let forged_big = forged(&k, 1, 0, 0, PUB, PUB + DAY, text.as_bytes());
    expect_invalid(&forged_big, "too large");

    let max = "a".repeat(MAX_FEED_TEXT_BYTES);
    let at_limit = FeedPost::sign(&k, 1, FeedPostKind::Post, 0, PUB, PUB + DAY, &max).unwrap();
    assert_eq!(at_limit.bytes.len(), MAX_FEED_POST_BYTES);
    assert_eq!(
        MAX_FEED_POST_BYTES,
        HEADER_BYTES + MAX_FEED_TEXT_BYTES + SIGNATURE_BYTES
    );
}

#[test]
fn lifetime_bounds() {
    let k = key(1);
    let short = forged(&k, 1, 0, 0, PUB, PUB + 999, b"x");
    expect_invalid(&short, "lifetime");
    let long = forged(&k, 1, 0, 0, PUB, PUB + 7 * DAY + 1, b"x");
    expect_invalid(&long, "lifetime");
    let zero = forged(&k, 1, 0, 0, PUB, PUB, b"x");
    expect_invalid(&zero, "expires must be after published");
    let backwards = forged(&k, 1, 0, 0, PUB, PUB - 1, b"x");
    expect_invalid(&backwards, "expires must be after published");

    // Exact bounds are accepted.
    FeedPost::sign(&k, 1, FeedPostKind::Post, 0, PUB, PUB + 1000, "x").unwrap();
    FeedPost::sign(&k, 1, FeedPostKind::Post, 0, PUB, PUB + 7 * DAY, "x").unwrap();
}

#[test]
fn kind_and_target_rules() {
    let k = key(1);
    expect_invalid(
        &forged(&k, 2, 2, 1, PUB, PUB + DAY, b"x"),
        "must not carry text",
    );
    expect_invalid(
        &forged(&k, 1, 0, 0, PUB, PUB + DAY, b""),
        "must not be empty",
    );
    expect_invalid(
        &forged(&k, 2, 1, 1, PUB, PUB + DAY, b""),
        "must not be empty",
    );
    expect_invalid(
        &forged(&k, 2, 1, 2, PUB, PUB + DAY, b"x"),
        "earlier post number",
    );
    expect_invalid(
        &forged(&k, 2, 1, 3, PUB, PUB + DAY, b"x"),
        "earlier post number",
    );
    expect_invalid(
        &forged(&k, 2, 1, 0, PUB, PUB + DAY, b"x"),
        "earlier post number",
    );
    expect_invalid(
        &forged(&k, 2, 2, 0, PUB, PUB + DAY, b""),
        "earlier post number",
    );
    expect_invalid(&forged(&k, 2, 0, 1, PUB, PUB + DAY, b"x"), "target 0");
    expect_invalid(&forged(&k, 0, 0, 0, PUB, PUB + DAY, b"x"), "number");
    expect_invalid(
        &forged(&k, 1, 3, 0, PUB, PUB + DAY, b"x"),
        "unknown post kind",
    );
}

#[test]
fn text_rules() {
    let k = key(1);
    expect_invalid(&forged(&k, 1, 0, 0, PUB, PUB + DAY, b"a\0b"), "NUL");
    expect_invalid(&forged(&k, 1, 0, 0, PUB, PUB + DAY, b"\xff"), "UTF-8");
}

#[test]
fn unknown_version_fails() {
    let mut bytes = sample(&key(1));
    bytes[0] = 2;
    expect_invalid(&bytes, "unsupported version");
}

#[test]
fn builder_rejects_the_same_rules() {
    let k = key(1);
    let fail = |number, kind, target, expires: u64, text: &str| {
        FeedPost::sign(&k, number, kind, target, PUB, expires, text).is_err()
    };
    assert!(fail(1, FeedPostKind::Post, 0, PUB + 999, "x"));
    assert!(fail(1, FeedPostKind::Post, 0, PUB + 7 * DAY + 1, "x"));
    assert!(fail(1, FeedPostKind::Post, 0, PUB, "x"));
    assert!(fail(1, FeedPostKind::Post, 0, PUB + DAY, ""));
    assert!(fail(2, FeedPostKind::Retraction, 1, PUB + DAY, "x"));
    assert!(fail(2, FeedPostKind::Correction, 2, PUB + DAY, "x"));
    assert!(fail(1, FeedPostKind::Post, 0, PUB + DAY, "a\0"));
    assert!(fail(0, FeedPostKind::Post, 0, PUB + DAY, "x"));
}

#[test]
fn feed_id_is_domain_separated_sha256_of_the_key() {
    let key = feed_key(4);
    let expected = Sha256::new()
        .chain_update(b"pathweft/feed-id/v1\0")
        .chain_update(key.as_bytes())
        .finalize();
    let id = key.feed_id().to_string();
    assert_eq!(id, hex::encode(expected));
    assert_eq!(id.len(), 64);
}

#[test]
fn public_key_text_is_strict_lowercase_hex() {
    let key = feed_key(5);
    let text = key.to_string();
    assert_eq!(text.parse::<FeedPublicKey>().unwrap(), key);
    assert!(text.to_uppercase().parse::<FeedPublicKey>().is_err());
    assert!(text[..63].parse::<FeedPublicKey>().is_err());
    assert!(format!("{text}0").parse::<FeedPublicKey>().is_err());
    assert!("0".repeat(64).parse::<FeedPublicKey>().is_err());
}

// ---- cards -------------------------------------------------------------

fn card_text(key: FeedPublicKey, name: Option<&str>) -> String {
    FeedCard::new(key, name.map(str::to_owned))
        .unwrap()
        .to_string()
}

#[test]
fn card_round_trip_with_and_without_name() {
    let key = feed_key(6);
    for name in [None, Some("news_1"), Some("A-b_9")] {
        let card = FeedCard::new(key, name.map(str::to_owned)).unwrap();
        let text = card.to_string();
        assert!(text.starts_with("pathweft:feed/1/"));
        assert!(text.len() <= MAX_CARD_CHARS);
        assert_eq!(FeedCard::parse(&text).unwrap(), card);
    }
}

#[test]
fn card_rejects_uppercase_hex() {
    let key = feed_key(6);
    let text = card_text(key, Some("news"));
    let hex = key.to_string();
    let upper = text.replacen(&hex, &hex.to_uppercase(), 1);
    assert!(FeedCard::parse(&upper).is_err());
}

#[test]
fn card_rejects_bad_checksum() {
    let text = card_text(feed_key(6), None);
    let mut damaged = text.clone();
    damaged.pop();
    damaged.push(if text.ends_with('0') { '1' } else { '0' });
    let err = FeedCard::parse(&damaged).unwrap_err();
    assert!(matches!(err, Error::InvalidFeed(msg) if msg.contains("checksum")));
}

#[test]
fn card_rejects_bad_names() {
    let key = feed_key(6);
    let hex = key.to_string();
    let long_name = "n".repeat(33);
    for name in ["bad name", "", long_name.as_str(), "dot.name"] {
        let sum = card_checksum(&key, Some(name));
        let text = format!("{CARD_PREFIX}{hex}/{sum}/{name}");
        assert!(
            matches!(FeedCard::parse(&text), Err(Error::InvalidFeed(msg)) if msg.contains("name")),
            "name {name:?} was accepted"
        );
    }
    assert!(FeedCard::new(key, Some("bad name".into())).is_err());
}

#[test]
fn card_rejects_too_long_unknown_version_extra_and_missing_fields() {
    let key = feed_key(6);
    let text = card_text(key, Some("news"));
    let long = format!("{text}{}", "/x".repeat(40));
    assert!(
        matches!(FeedCard::parse(&long), Err(Error::InvalidFeed(msg)) if msg.contains("too long"))
    );
    assert!(FeedCard::parse(&text.replace("feed/1/", "feed/2/")).is_err());
    assert!(FeedCard::parse(&format!("{text}/extra/more")).is_err());
    let no_sum = format!("{CARD_PREFIX}{}", key);
    assert!(
        matches!(FeedCard::parse(&no_sum), Err(Error::InvalidFeed(msg)) if msg.contains("checksum"))
    );
    assert!(FeedCard::parse(&format!("{CARD_PREFIX}abc/1234")).is_err());
    assert!(FeedCard::parse("").is_err());
}

#[test]
fn feed_card_and_contact_card_never_parse_as_each_other() {
    let contact = Identity::from_seed([3; 32]).unwrap().public_key();
    let contact_text = ContactCard::new(contact, Some("alice".into()))
        .unwrap()
        .to_string();
    let contact_bare = ContactCard::new(contact, None).unwrap().to_string();
    let feed_text = card_text(feed_key(3), Some("alice"));
    let feed_bare = card_text(feed_key(3), None);

    assert!(FeedCard::parse(&contact_text).is_err());
    assert!(FeedCard::parse(&contact_bare).is_err());
    assert!(ContactCard::parse(&feed_text).is_err());
    assert!(ContactCard::parse(&feed_bare).is_err());

    // Same key and name with the other prefix must fail on the checksum,
    // because the checksum domains differ.
    assert!(
        FeedCard::parse(&contact_text.replace("pathweft:contact/2/", "pathweft:feed/1/")).is_err()
    );
    assert!(
        ContactCard::parse(&feed_text.replace("pathweft:feed/1/", "pathweft:contact/2/")).is_err()
    );
}

// ---- store -------------------------------------------------------------

fn store_with(feed: FeedPublicKey) -> FeedStore {
    let mut store = FeedStore::new();
    store.follow(feed).unwrap();
    store
}

#[test]
fn unfollowed_feed_is_ignored_but_still_verified() {
    let k = key(7);
    let mut store = FeedStore::new();
    let bytes = sample(&k);
    assert_eq!(
        store.ingest(&bytes, None).unwrap(),
        IngestOutcome::Ignored(IgnoreReason::NotFollowed)
    );
    let mut bad = bytes.clone();
    bad[70] ^= 1;
    assert!(store.ingest(&bad, None).is_err());
    assert!(store.ingest(&[1, 2, 3], None).is_err());

    store.follow(FeedPublicKey(k.public_bytes())).unwrap();
    assert_eq!(store.ingest(&bytes, None).unwrap(), IngestOutcome::Stored);
    assert_eq!(store.visible(&FeedPublicKey(k.public_bytes())).len(), 1);
}

#[test]
fn identical_bytes_are_duplicates() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let bytes = sample(&k);
    assert_eq!(store.ingest(&bytes, None).unwrap(), IngestOutcome::Stored);
    assert_eq!(
        store.ingest(&bytes, None).unwrap(),
        IngestOutcome::Duplicate
    );
    assert_eq!(store.visible(&feed).len(), 1);
    assert!(store.conflicts(&feed).is_empty());
}

#[test]
fn same_number_different_bytes_is_a_conflict() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let first = signed(&k, 1, FeedPostKind::Post, 0, "first");
    let second = signed(&k, 1, FeedPostKind::Post, 0, "second");
    assert_eq!(store.ingest(&first, None).unwrap(), IngestOutcome::Stored);
    assert_eq!(
        store.ingest(&second, None).unwrap(),
        IngestOutcome::Conflict
    );
    assert_eq!(store.conflicts(&feed), vec![1]);
    assert!(store.conflicts(&feed_key(8)).is_empty());
    let visible = store.visible(&feed);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].text, "first");
}

#[test]
fn correction_replaces_display_text_and_is_marked() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    store.ingest(&sample(&k), None).unwrap();
    let fix = signed(&k, 2, FeedPostKind::Correction, 1, "fixed");
    assert_eq!(store.ingest(&fix, None).unwrap(), IngestOutcome::Corrected);
    assert_eq!(
        store.visible(&feed),
        vec![DisplayPost {
            number: 1,
            published_ms: PUB,
            expires_ms: PUB + DAY,
            text: "fixed".into(),
            corrected: true,
        }]
    );

    // A newer correction wins; an older one arriving late is superseded.
    let newer = signed(&k, 3, FeedPostKind::Correction, 1, "newer");
    assert_eq!(
        store.ingest(&newer, None).unwrap(),
        IngestOutcome::Corrected
    );
    assert_eq!(store.visible(&feed)[0].text, "newer");
    assert_eq!(
        store.ingest(&fix, None).unwrap(),
        IngestOutcome::Ignored(IgnoreReason::Superseded)
    );
    assert_eq!(store.visible(&feed)[0].text, "newer");
}

#[test]
fn correction_for_unknown_target_is_ignored() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let orphan = signed(&k, 5, FeedPostKind::Correction, 4, "orphan");
    assert_eq!(
        store.ingest(&orphan, None).unwrap(),
        IngestOutcome::Ignored(IgnoreReason::TargetUnknown)
    );
    assert!(store.visible(&feed).is_empty());
}

#[test]
fn retraction_hides_post_and_drops_late_arrival_of_target() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let one = sample(&k);
    let two = signed(&k, 2, FeedPostKind::Post, 0, "two");
    store.ingest(&one, None).unwrap();
    store.ingest(&two, None).unwrap();
    let retract = signed(&k, 3, FeedPostKind::Retraction, 2, "");
    assert_eq!(
        store.ingest(&retract, None).unwrap(),
        IngestOutcome::Retracted
    );
    let numbers: Vec<u64> = store.visible(&feed).iter().map(|p| p.number).collect();
    assert_eq!(numbers, vec![1]);

    // A second retraction for the same target is superseded.
    let again = signed(&k, 4, FeedPostKind::Retraction, 2, "");
    assert_eq!(
        store.ingest(&again, None).unwrap(),
        IngestOutcome::Ignored(IgnoreReason::Superseded)
    );
    // The retracted target is not shown again, even when it arrives late.
    assert_eq!(
        store.ingest(&two, None).unwrap(),
        IngestOutcome::Ignored(IgnoreReason::Retracted)
    );

    // Retraction arriving before its target: the target is dropped on arrival.
    let early = signed(&k, 10, FeedPostKind::Retraction, 9, "");
    assert_eq!(
        store.ingest(&early, None).unwrap(),
        IngestOutcome::Retracted
    );
    let late_target = signed(&k, 9, FeedPostKind::Post, 0, "late");
    assert_eq!(
        store.ingest(&late_target, None).unwrap(),
        IngestOutcome::Ignored(IgnoreReason::Retracted)
    );
    assert_eq!(store.visible(&feed).len(), 1);
}

#[test]
fn per_feed_post_cap_evicts_oldest_numbers() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    for n in 1..=65 {
        let bytes = signed(&k, n, FeedPostKind::Post, 0, "p");
        assert_eq!(store.ingest(&bytes, None).unwrap(), IngestOutcome::Stored);
    }
    let visible = store.visible(&feed);
    assert_eq!(visible.len(), MAX_POSTS_PER_FEED);
    assert_eq!(visible[0].number, 2);
    assert_eq!(visible[63].number, 65);

    // Number 1 was evicted and is refused when it comes back.
    let evicted = signed(&k, 1, FeedPostKind::Post, 0, "p");
    assert_eq!(
        store.ingest(&evicted, None).unwrap(),
        IngestOutcome::Ignored(IgnoreReason::BelowWindow)
    );
    // A newer post pushes out the next oldest.
    let next = signed(&k, 66, FeedPostKind::Post, 0, "p");
    assert_eq!(store.ingest(&next, None).unwrap(), IngestOutcome::Stored);
    assert_eq!(store.visible(&feed)[0].number, 3);
}

#[test]
fn retraction_marker_cap_is_bounded_and_refuses_evicted_targets() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    for target in 1..=65_u64 {
        let retract = signed(&k, 1000 + target, FeedPostKind::Retraction, target, "");
        assert_eq!(
            store.ingest(&retract, None).unwrap(),
            IngestOutcome::Retracted
        );
    }
    assert_eq!(
        store.feeds[&feed].tombstones.len(),
        MAX_RETRACTIONS_PER_FEED
    );
    // Target 1 fell out of the marker cap and is below the window now.
    let target_one = signed(&k, 1, FeedPostKind::Post, 0, "x");
    assert_eq!(
        store.ingest(&target_one, None).unwrap(),
        IngestOutcome::Ignored(IgnoreReason::BelowWindow)
    );
    // Target 2 still has a marker, so it is retracted on arrival.
    let target_two = signed(&k, 2, FeedPostKind::Post, 0, "x");
    assert_eq!(
        store.ingest(&target_two, None).unwrap(),
        IngestOutcome::Ignored(IgnoreReason::Retracted)
    );
    // Evicting a marker protects only its target number, so newer posts still
    // arrive, including numbers above the retraction numbers.
    let fresh = signed(&k, 500, FeedPostKind::Post, 0, "fresh");
    assert_eq!(store.ingest(&fresh, None).unwrap(), IngestOutcome::Stored);
    let above = signed(&k, 1001, FeedPostKind::Post, 0, "above");
    assert_eq!(store.ingest(&above, None).unwrap(), IngestOutcome::Stored);
}

#[test]
fn follow_cap_and_unfollow() {
    let mut store = FeedStore::new();
    for n in 0..MAX_FOLLOWED_FEEDS as u8 {
        store.follow(feed_key(10 + n)).unwrap();
    }
    assert_eq!(store.followed().len(), MAX_FOLLOWED_FEEDS);
    assert!(
        store.follow(feed_key(10)).is_ok(),
        "re-following is a no-op"
    );
    assert!(store.follow(feed_key(200)).is_err());
    assert!(store.unfollow(&feed_key(10)));
    assert!(!store.unfollow(&feed_key(10)));
    assert!(store.follow(feed_key(200)).is_ok());
}

#[test]
fn expiry_with_and_without_a_trusted_clock() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let post = |number: u64, published: u64, expires: u64| {
        FeedPost::sign(&k, number, FeedPostKind::Post, 0, published, expires, "x")
            .unwrap()
            .bytes
    };

    // With a clock: a post at or past its expiry is dropped on arrival.
    let live = post(1, 1000, 2000);
    assert_eq!(
        store.ingest(&live, Some(1999)).unwrap(),
        IngestOutcome::Stored
    );
    let dead = post(2, 1000, 2000);
    assert_eq!(
        store.ingest(&dead, Some(2000)).unwrap(),
        IngestOutcome::Expired
    );
    assert_eq!(store.visible(&feed).len(), 1);

    // Without a clock: stored, then removed by prune once the clock says so.
    let unclocked = post(3, 1000, 2000);
    assert_eq!(
        store.ingest(&unclocked, None).unwrap(),
        IngestOutcome::Stored
    );
    assert_eq!(store.visible(&feed).len(), 2);
    store.prune(1999);
    assert_eq!(store.visible(&feed).len(), 2);
    store.prune(2000);
    assert!(store.visible(&feed).is_empty());
}

#[test]
fn visible_for_unknown_feed_is_empty() {
    assert!(FeedStore::new().visible(&feed_key(42)).is_empty());
}

// ---- export and restore ------------------------------------------------

/// Apply the same probes to both stores and check every outcome matches.
fn assert_same_behaviour(
    a: &mut FeedStore,
    b: &mut FeedStore,
    probes: &[Vec<u8>],
    now: Option<u64>,
) {
    for probe in probes {
        assert_eq!(
            a.ingest(probe, now).unwrap(),
            b.ingest(probe, now).unwrap(),
            "restored store reacts differently to a probe"
        );
    }
}

#[test]
fn export_restore_round_trip_keeps_visible_output_markers_and_behaviour() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let other = key(8);
    store.follow(FeedPublicKey(other.public_bytes())).unwrap();
    for n in 1..=5 {
        store
            .ingest(
                &signed(&k, n, FeedPostKind::Post, 0, &format!("p{n}")),
                None,
            )
            .unwrap();
    }
    store
        .ingest(
            &signed(&k, 6, FeedPostKind::Correction, 2, "two, fixed"),
            None,
        )
        .unwrap();
    store
        .ingest(&signed(&k, 7, FeedPostKind::Retraction, 3, ""), None)
        .unwrap();
    // Same number as post 4, different bytes: marks the feed as conflicting.
    assert_eq!(
        store
            .ingest(&signed(&k, 4, FeedPostKind::Post, 0, "forged four"), None)
            .unwrap(),
        IngestOutcome::Conflict
    );

    let exported = store.export(0);
    let mut restored = FeedStore::restore(exported.clone(), 0).unwrap();
    assert_eq!(
        restored.export(0),
        exported,
        "export is stable across restore"
    );
    assert_eq!(restored.followed(), store.followed());
    assert_eq!(restored.visible(&feed), store.visible(&feed));
    assert_eq!(restored.conflicts(&feed), vec![4]);
    assert_eq!(restored.conflicts(&feed), store.conflicts(&feed));
    assert!(restored.visible(&feed).iter().any(|p| p.corrected));
    let numbers: Vec<u64> = restored.visible(&feed).iter().map(|p| p.number).collect();
    assert_eq!(numbers, vec![1, 2, 4, 5]);

    let mut original = store.clone();
    let probes = vec![
        sample(&k),                                              // duplicate of post 1
        signed(&k, 4, FeedPostKind::Post, 0, "another forgery"), // conflict again
        signed(&k, 3, FeedPostKind::Post, 0, "late"),            // retracted target
        signed(&k, 6, FeedPostKind::Correction, 2, "newer fix"), // superseded or applied
        signed(&k, 8, FeedPostKind::Correction, 2, "later fix"), // new correction
        signed(&k, 9, FeedPostKind::Retraction, 5, ""),          // retraction of held post
        signed(&k, 12, FeedPostKind::Retraction, 11, ""),        // early retraction
        signed(&k, 11, FeedPostKind::Post, 0, "early target"),   // dropped on arrival
    ];
    assert_same_behaviour(&mut original, &mut restored, &probes, None);
    assert_eq!(original.visible(&feed), restored.visible(&feed));
    assert_eq!(original.conflicts(&feed), restored.conflicts(&feed));
    assert_eq!(restored.export(0), original.export(0));
}

#[test]
fn restored_store_keeps_retracted_posts_and_floor_refused() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    store.ingest(&sample(&k), None).unwrap();
    store
        .ingest(&signed(&k, 2, FeedPostKind::Retraction, 1, ""), None)
        .unwrap();
    let mut restored = FeedStore::restore(store.export(0), 0).unwrap();
    assert_eq!(
        restored.ingest(&sample(&k), None).unwrap(),
        IngestOutcome::Ignored(IgnoreReason::Retracted),
        "a retracted post must not reappear after a restart"
    );

    // Fill to the cap so number 1 is evicted and the floor moves past it.
    let mut full = store_with(feed);
    for n in 1..=65 {
        full.ingest(&signed(&k, n, FeedPostKind::Post, 0, "p"), None)
            .unwrap();
    }
    let mut restored_full = FeedStore::restore(full.export(0), 0).unwrap();
    assert_eq!(
        restored_full
            .ingest(&signed(&k, 1, FeedPostKind::Post, 0, "p"), None)
            .unwrap(),
        IngestOutcome::Ignored(IgnoreReason::BelowWindow)
    );
    assert_eq!(restored_full.visible(&feed).len(), MAX_POSTS_PER_FEED);
}

#[test]
fn restore_rejects_inconsistent_or_tampered_state() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let other = key(8);
    let post_one = sample(&k);
    let post_two = signed(&k, 2, FeedPostKind::Post, 0, "two");
    let correction = signed(&k, 3, FeedPostKind::Correction, 2, "two fixed");
    let retraction = signed(&k, 4, FeedPostKind::Retraction, 1, "");
    let feed_entry = |items: Vec<Vec<u8>>| ExportedFeed {
        key: feed,
        floor: 0,
        items: items
            .into_iter()
            .map(|bytes| ExportedItem {
                bytes,
                hops: 0,
                age_ms: 0,
            })
            .collect(),
        conflicts: vec![],
    };
    let rejects = |feeds: Vec<ExportedFeed>| FeedStore::restore(feeds, 0).is_err();

    assert!(rejects(vec![feed_entry(vec![
        post_one.clone(),
        post_one.clone()
    ])]));
    assert!(rejects(vec![feed_entry(vec![correction.clone()])]));
    assert!(rejects(vec![feed_entry(vec![
        post_one.clone(),
        retraction.clone()
    ])]));
    assert!(rejects(vec![feed_entry(vec![
        post_one.clone(),
        post_two.clone(),
        correction.clone(),
        signed(&k, 5, FeedPostKind::Correction, 2, "second fix"),
    ])]));
    assert!(rejects(vec![feed_entry(vec![
        post_one.clone(),
        signed(&k, 10, FeedPostKind::Retraction, 9, ""),
        signed(&k, 11, FeedPostKind::Retraction, 9, ""),
    ])]));
    assert!(rejects(vec![ExportedFeed {
        key: FeedPublicKey(other.public_bytes()),
        floor: 0,
        items: vec![ExportedItem {
            bytes: post_one.clone(),
            hops: 0,
            age_ms: 0
        }],
        conflicts: vec![],
    }]));
    assert!(rejects(vec![ExportedFeed {
        conflicts: vec![1, 1],
        ..feed_entry(vec![post_one.clone()])
    }]));
    assert!(rejects(vec![ExportedFeed {
        conflicts: (1..=MAX_POSTS_PER_FEED as u64 + 1).collect(),
        ..feed_entry(vec![])
    }]));
    assert!(rejects(vec![feed_entry(vec![]), feed_entry(vec![])]));
    assert!(rejects(
        (0..=MAX_FOLLOWED_FEEDS as u8)
            .map(|n| ExportedFeed {
                key: feed_key(n + 1),
                floor: 0,
                items: vec![],
                conflicts: vec![],
            })
            .collect()
    ));
    let mut tampered = post_one.clone();
    tampered[70] ^= 1;
    assert!(rejects(vec![feed_entry(vec![tampered])]));
    assert!(rejects(vec![feed_entry(vec![vec![1, 2, 3]])]));

    // Sanity: the same material in a valid arrangement restores.
    assert!(FeedStore::restore(vec![feed_entry(vec![post_one, post_two, correction])], 0).is_ok());
}

#[test]
fn future_dated_posts_are_refused_when_a_clock_is_available() {
    let k = key(8);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let now = 1_000_000_u64;
    let lifetime = MAX_LIFETIME_MS;
    let sign = |number: u64, published: u64| {
        FeedPost::sign(
            &k,
            number,
            FeedPostKind::Post,
            0,
            published,
            published + lifetime,
            "x",
        )
        .unwrap()
        .bytes
    };
    // Years ahead: would otherwise outlive the 7-day ceiling.
    let far = sign(1, now + 3 * 365 * 24 * 3600 * 1000);
    assert_eq!(
        store.ingest(&far, Some(now)).unwrap(),
        IngestOutcome::Ignored(IgnoreReason::FutureDated)
    );
    // Just past the tolerance is refused; exactly at it is accepted.
    let late = sign(2, now + FUTURE_TOLERANCE_MS + 1);
    assert_eq!(
        store.ingest(&late, Some(now)).unwrap(),
        IngestOutcome::Ignored(IgnoreReason::FutureDated)
    );
    let ok = sign(3, now + FUTURE_TOLERANCE_MS);
    assert_eq!(store.ingest(&ok, Some(now)).unwrap(), IngestOutcome::Stored);
    // Without a trusted clock the rule cannot apply.
    let no_clock = sign(4, now + 3 * 365 * 24 * 3600 * 1000);
    assert_eq!(
        store.ingest(&no_clock, None).unwrap(),
        IngestOutcome::Stored
    );
}

// ---- reach and age (Phase 2 step A) -------------------------------------

fn arrival(hops_left: u8, age_ms: u64) -> Arrival {
    Arrival { hops_left, age_ms }
}

fn signed_with_lifetime(
    k: &SigningKey,
    number: u64,
    kind: FeedPostKind,
    target: u64,
    text: &str,
    lifetime: u64,
) -> Vec<u8> {
    FeedPost::sign(k, number, kind, target, PUB, PUB + lifetime, text)
        .unwrap()
        .bytes
}

#[test]
fn hops_left_three_is_stored_as_two_and_offered_as_two() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let bytes = sample(&k);
    assert_eq!(
        store.ingest_with(&bytes, arrival(3, 0), None, 0).unwrap(),
        IngestOutcome::Stored
    );
    assert_eq!(store.offerable_numbers(&feed, 0), vec![1]);
    let offers = store.offered(&feed, &[1], 0);
    assert_eq!(
        offers,
        vec![Offered {
            hops_left: 2,
            age_ms: 0,
            bytes: bytes.clone(),
        }]
    );
    assert_eq!(store.forward_info(&feed, 1, 0), Some(offers[0].clone()));
}

#[test]
fn one_handoff_left_is_held_but_never_offered() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let bytes = sample(&k);
    assert_eq!(
        store.ingest_with(&bytes, arrival(1, 0), None, 0).unwrap(),
        IngestOutcome::Stored
    );
    assert_eq!(store.visible(&feed).len(), 1);
    assert!(store.offerable_numbers(&feed, 0).is_empty());
    assert!(store.offered(&feed, &[1], 0).is_empty());
    assert_eq!(store.forward_info(&feed, 1, 0), None);
}

#[test]
fn zero_handoffs_is_refused_with_no_reach_and_stores_nothing() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let bytes = sample(&k);
    assert_eq!(
        store.ingest_with(&bytes, arrival(0, 0), None, 0).unwrap(),
        IngestOutcome::Ignored(IgnoreReason::NoReach)
    );
    assert!(store.visible(&feed).is_empty());
    // A later arrival with reach is still accepted: NoReach stores nothing.
    assert_eq!(
        store.ingest_with(&bytes, arrival(2, 0), None, 0).unwrap(),
        IngestOutcome::Stored
    );
}

#[test]
fn wire_hops_above_the_maximum_are_clamped() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let bytes = sample(&k);
    store.ingest_with(&bytes, arrival(9, 0), None, 0).unwrap();
    let offers = store.offered(&feed, &[1], 0);
    assert_eq!(offers[0].hops_left, MAX_FEED_HOPS - 1);
}

#[test]
fn a_duplicate_never_upgrades_reach_or_resets_age() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let bytes = sample(&k);
    store.ingest_with(&bytes, arrival(3, 0), None, 0).unwrap();
    // Same bytes again with more reach and a fresh age: no change at all.
    assert_eq!(
        store.ingest_with(&bytes, arrival(3, 0), None, 500).unwrap(),
        IngestOutcome::Duplicate
    );
    let offers = store.offered(&feed, &[1], 600);
    assert_eq!(offers[0].hops_left, 2);
    assert_eq!(
        offers[0].age_ms, 600,
        "age keeps counting from first arrival"
    );
    // A device that only held it with one handoff left stays that way.
    let mut weak = store_with(feed);
    weak.ingest_with(&bytes, arrival(1, 0), None, 0).unwrap();
    assert_eq!(
        weak.ingest_with(&bytes, arrival(3, 0), None, 0).unwrap(),
        IngestOutcome::Duplicate
    );
    assert!(weak.offerable_numbers(&feed, 0).is_empty());
}

#[test]
fn a_publisher_with_three_hops_reaches_three_devices_and_never_a_fourth() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let bytes = sample(&k);
    // Index 0 is the publisher's own store; 1 to 4 are the devices after it.
    let mut stores: Vec<FeedStore> = (0..5).map(|_| store_with(feed)).collect();
    assert_eq!(
        stores[0].ingest_own(&bytes, 3, None, 0).unwrap(),
        IngestOutcome::Stored
    );
    assert_eq!(stores[0].offered(&feed, &[1], 0)[0].hops_left, 3);
    // Each of P, A and B relays what it just accepted to the next device.
    for hop in 0..3 {
        let offer = stores[hop].forward_info(&feed, 1, 0).unwrap();
        assert_eq!(
            stores[hop + 1]
                .ingest_with(
                    &offer.bytes,
                    arrival(offer.hops_left, offer.age_ms),
                    None,
                    0
                )
                .unwrap(),
            IngestOutcome::Stored
        );
    }
    // Stored hops: A 2, B 1, C 0.
    assert_eq!(stores[1].offered(&feed, &[1], 0)[0].hops_left, 2);
    assert_eq!(stores[2].offered(&feed, &[1], 0)[0].hops_left, 1);
    // C holds it with no handoffs left, so it has nothing to offer.
    assert_eq!(stores[3].visible(&feed).len(), 1);
    assert_eq!(stores[3].forward_info(&feed, 1, 0), None);
    assert!(stores[3].offered(&feed, &[1], 0).is_empty());
    // D never gets it, by push or by sync.
    assert!(stores[4].visible(&feed).is_empty());
    assert!(stores[3].offerable_numbers(&feed, 0).is_empty());
}

#[test]
fn a_publisher_with_one_hop_reaches_one_device_only() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let bytes = sample(&k);
    let mut publisher = store_with(feed);
    let mut first = store_with(feed);
    publisher.ingest_own(&bytes, 1, None, 0).unwrap();
    let offer = publisher.forward_info(&feed, 1, 0).unwrap();
    assert_eq!(offer.hops_left, 1);
    assert_eq!(
        first
            .ingest_with(
                &offer.bytes,
                arrival(offer.hops_left, offer.age_ms),
                None,
                0
            )
            .unwrap(),
        IngestOutcome::Stored
    );
    assert_eq!(first.visible(&feed).len(), 1);
    assert_eq!(
        first.forward_info(&feed, 1, 0),
        None,
        "the first device does not relay"
    );
}

#[test]
fn own_hops_are_clamped_to_one_through_three_and_stored_as_is() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let bytes = sample(&k);
    for (requested, stored) in [(0_u8, 1_u8), (1, 1), (2, 2), (3, 3), (9, 3)] {
        let mut store = store_with(feed);
        assert_eq!(
            store.ingest_own(&bytes, requested, None, 0).unwrap(),
            IngestOutcome::Stored
        );
        assert_eq!(
            store.offered(&feed, &[1], 0)[0].hops_left,
            stored,
            "publisher hops {requested}"
        );
    }
}

#[test]
fn own_posts_follow_the_same_rules_as_received_ones() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let bytes = sample(&k);
    assert_eq!(
        FeedStore::new().ingest_own(&bytes, 3, None, 0).unwrap(),
        IngestOutcome::Ignored(IgnoreReason::NotFollowed)
    );
    let mut store = store_with(feed);
    assert_eq!(
        store.ingest_own(&bytes, 3, Some(PUB + DAY), 0).unwrap(),
        IngestOutcome::Expired
    );
    assert_eq!(
        store.ingest_own(&bytes, 3, None, 0).unwrap(),
        IngestOutcome::Stored
    );
    let other = signed(&k, 1, FeedPostKind::Post, 0, "other");
    assert_eq!(
        store.ingest_own(&other, 3, None, 0).unwrap(),
        IngestOutcome::Conflict
    );
}

/// A correction whose target has not arrived: refused as `TargetUnknown`.
fn junk_correction(k: &SigningKey, number: u64) -> Vec<u8> {
    signed(k, number, FeedPostKind::Correction, number - 1, "junk")
}

#[test]
fn junk_refusals_do_not_consume_the_lacking_cap() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    for n in 100..130 {
        assert_eq!(
            store
                .ingest_with(&junk_correction(&k, n), arrival(3, 0), None, 0)
                .unwrap(),
            IngestOutcome::Ignored(IgnoreReason::TargetUnknown)
        );
    }
    let mut wanted: Vec<u64> = (100..130).collect();
    wanted.extend(500..505);
    assert_eq!(
        store.lacking(&feed, &wanted),
        (500..505).collect::<Vec<u64>>(),
        "refused junk must not fill the 24-number cap"
    );
}

#[test]
fn refused_numbers_only_stop_lacking_not_a_direct_ingest() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let fix = signed(&k, 3, FeedPostKind::Correction, 2, "fixed");
    assert_eq!(
        store.ingest(&fix, None).unwrap(),
        IngestOutcome::Ignored(IgnoreReason::TargetUnknown)
    );
    assert!(store.lacking(&feed, &[3]).is_empty());
    // The target arrives later; the refused correction is now ingestible directly.
    store
        .ingest(&signed(&k, 2, FeedPostKind::Post, 0, "two"), None)
        .unwrap();
    assert_eq!(store.ingest(&fix, None).unwrap(), IngestOutcome::Corrected);
    assert_eq!(store.visible(&feed)[0].text, "fixed");
}

#[test]
fn stored_duplicate_and_expired_outcomes_are_not_remembered_as_refused() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let one = sample(&k);
    assert_eq!(store.ingest(&one, None).unwrap(), IngestOutcome::Stored);
    assert_eq!(store.ingest(&one, None).unwrap(), IngestOutcome::Duplicate);
    let short = signed_with_lifetime(&k, 2, FeedPostKind::Post, 0, "short", 2000);
    assert_eq!(
        store
            .ingest_with(&short, arrival(3, 2000), None, 0)
            .unwrap(),
        IngestOutcome::Expired
    );
    let late = signed(&k, 3, FeedPostKind::Post, 0, "late");
    assert_eq!(
        store.ingest(&late, Some(PUB + DAY)).unwrap(),
        IngestOutcome::Expired
    );
    assert!(store.feeds[&feed].refused.is_empty());
}

#[test]
fn refused_set_is_bounded_and_evicts_the_smallest_number() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    for n in 1000..1200 {
        store
            .ingest_with(&junk_correction(&k, n), arrival(3, 0), None, 0)
            .unwrap();
    }
    let refused = &store.feeds[&feed].refused;
    assert_eq!(refused.len(), 192);
    assert_eq!(refused.first(), Some(&1008), "1000 to 1007 were evicted");
    assert!(refused.contains(&1199));
}

#[test]
fn refused_hints_are_cleared_by_discard_unfollow_and_restore() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    for n in 100..103 {
        store
            .ingest_with(&junk_correction(&k, n), arrival(3, 0), None, 0)
            .unwrap();
    }
    assert_eq!(store.feeds[&feed].refused.len(), 3);
    let restored = FeedStore::restore(store.export(0), 0).unwrap();
    assert!(restored.feeds[&feed].refused.is_empty());
    store.discard_items();
    assert!(store.feeds[&feed].refused.is_empty());
    for n in 100..103 {
        store
            .ingest_with(&junk_correction(&k, n), arrival(3, 0), None, 0)
            .unwrap();
    }
    assert!(store.unfollow(&feed));
    store.follow(feed).unwrap();
    assert!(store.feeds[&feed].refused.is_empty());
}

#[test]
fn an_item_already_at_its_lifetime_is_expired_on_arrival() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let bytes = signed_with_lifetime(&k, 1, FeedPostKind::Post, 0, "short", 2000);
    assert_eq!(
        store
            .ingest_with(&bytes, arrival(3, 2000), None, 0)
            .unwrap(),
        IngestOutcome::Expired
    );
    assert!(store.visible(&feed).is_empty());
    assert_eq!(
        store
            .ingest_with(&bytes, arrival(3, 1999), None, 0)
            .unwrap(),
        IngestOutcome::Stored
    );
}

#[test]
fn age_counts_arrival_age_plus_injected_monotonic_time() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let bytes = signed_with_lifetime(&k, 1, FeedPostKind::Post, 0, "x", 2000);
    assert_eq!(
        store
            .ingest_with(&bytes, arrival(3, 1000), None, 0)
            .unwrap(),
        IngestOutcome::Stored
    );
    assert_eq!(store.offered(&feed, &[1], 500)[0].age_ms, 1500);
    assert_eq!(store.offered(&feed, &[1], 999).len(), 1);
    assert_eq!(store.offerable_numbers(&feed, 999), vec![1]);
    // At the lifetime (age 2000) the item is gone from every read.
    assert!(store.offerable_numbers(&feed, 1000).is_empty());
    assert!(store.offered(&feed, &[1], 1000).is_empty());
    assert_eq!(store.forward_info(&feed, 1, 1000), None);
}

#[test]
fn ping_pong_between_clockless_stores_never_outlives_the_lifetime() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let lifetime: u64 = 10_000;
    let bytes = signed_with_lifetime(&k, 1, FeedPostKind::Post, 0, "ping", lifetime);
    let mut a = store_with(feed);
    let mut b = store_with(feed);
    assert_eq!(
        a.ingest_with(&bytes, arrival(MAX_FEED_HOPS, 0), None, 0)
            .unwrap(),
        IngestOutcome::Stored
    );
    let mut last_offer_ms = 0;
    for mono in (500_u64..=lifetime + 2_000).step_by(500) {
        if mono == 5_000 {
            // B restarts without a trusted clock and forgets its copy.
            b.discard_items();
        }
        if let Some(offer) = a.forward_info(&feed, 1, mono) {
            assert_eq!(offer.age_ms, mono, "age carries across handoffs");
            last_offer_ms = mono;
            let expected = if mono == 500 || mono == 5_000 {
                IngestOutcome::Stored
            } else {
                IngestOutcome::Duplicate
            };
            assert_eq!(
                b.ingest_with(
                    &offer.bytes,
                    arrival(offer.hops_left, offer.age_ms),
                    None,
                    mono
                )
                .unwrap(),
                expected
            );
        }
        if let Some(offer) = b.forward_info(&feed, 1, mono) {
            assert_eq!(offer.age_ms, mono, "age carries across handoffs");
            last_offer_ms = mono;
            assert_eq!(
                a.ingest_with(
                    &offer.bytes,
                    arrival(offer.hops_left, offer.age_ms),
                    None,
                    mono
                )
                .unwrap(),
                IngestOutcome::Duplicate
            );
        }
    }
    assert!(
        last_offer_ms < lifetime,
        "the post was offered after its lifetime"
    );
    let end = lifetime + 2_000;
    assert!(a.offerable_numbers(&feed, end).is_empty());
    assert!(b.offerable_numbers(&feed, end).is_empty());
    assert_eq!(
        a.ingest_with(&bytes, arrival(MAX_FEED_HOPS, lifetime), None, end)
            .unwrap(),
        IngestOutcome::Expired
    );
    assert_eq!(
        b.ingest_with(&bytes, arrival(MAX_FEED_HOPS, lifetime), None, end)
            .unwrap(),
        IngestOutcome::Expired
    );
}

#[test]
fn offered_is_ascending_offerable_and_considers_at_most_five_numbers() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    for n in [1, 2, 3, 4, 5, 6, 7, 8] {
        let hops = if n == 6 { 1 } else { 3 };
        let bytes = signed(&k, n, FeedPostKind::Post, 0, "p");
        store
            .ingest_with(&bytes, arrival(hops, 0), None, 0)
            .unwrap();
    }
    // Number 6 has no handoffs left, so it is held but not offered.
    assert_eq!(store.offerable_numbers(&feed, 0), vec![1, 2, 3, 4, 5, 7, 8]);
    // Only the first five requested numbers count: 5 is ignored.
    let numbers: Vec<u64> = store
        .offered(&feed, &[7, 6, 2, 8, 1, 5], 0)
        .iter()
        .map(offer_number)
        .collect();
    assert_eq!(numbers, vec![1, 2, 7, 8]);
}

fn offer_number(offer: &Offered) -> u64 {
    FeedPost::decode_verified(&offer.bytes).unwrap().number
}

#[test]
fn lacking_counts_posts_corrections_and_markers_as_held() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    store
        .ingest(&signed(&k, 1, FeedPostKind::Post, 0, "a"), None)
        .unwrap();
    store
        .ingest(&signed(&k, 2, FeedPostKind::Post, 0, "b"), None)
        .unwrap();
    store
        .ingest(&signed(&k, 3, FeedPostKind::Correction, 1, "a2"), None)
        .unwrap();
    store
        .ingest(&signed(&k, 4, FeedPostKind::Retraction, 2, ""), None)
        .unwrap();
    // Post 2 was retracted, so only the marker (held as number 4) is held; 2 is wanted.
    assert_eq!(store.lacking(&feed, &[0, 1, 2, 3, 4, 5, 6]), vec![2, 5, 6]);
    assert!(store.lacking(&feed, &[0]).is_empty(), "0 is never a number");
}

#[test]
fn lacking_is_ascending_deduplicated_capped_and_empty_when_unfollowed() {
    let feed = feed_key(9);
    let store = store_with(feed);
    assert_eq!(store.lacking(&feed, &[30, 5, 30, 7]), vec![5, 7, 30]);
    let many: Vec<u64> = (1..=100).collect();
    assert_eq!(
        store.lacking(&feed, &many),
        (1..=MAX_FEED_CATCHUP_ITEMS_PER_ROUND as u64).collect::<Vec<u64>>()
    );
    assert!(FeedStore::new().lacking(&feed, &[1, 2]).is_empty());
}

#[test]
fn lacking_ignores_numbers_at_or_below_the_floor() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    for n in 1..=65 {
        store
            .ingest(&signed(&k, n, FeedPostKind::Post, 0, "p"), None)
            .unwrap();
    }
    // Number 1 was evicted by the cap, so the floor is 1 and 1 is not wanted.
    assert_eq!(store.lacking(&feed, &[1, 2, 66, 67]), vec![66, 67]);
}

#[test]
fn gap_is_listed_when_a_device_holds_21_to_26_and_lacks_10_to_20() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    for n in 21..=26 {
        store
            .ingest(&signed(&k, n, FeedPostKind::Post, 0, "p"), None)
            .unwrap();
    }
    let wanted: Vec<u64> = (10..=26).collect();
    assert_eq!(
        store.lacking(&feed, &wanted),
        (10..=20).collect::<Vec<u64>>()
    );
}

#[test]
fn deep_feed_catches_up_over_several_rounds_of_24_numbers() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut sender = store_with(feed);
    for n in 1..=60 {
        sender
            .ingest_with(
                &signed(&k, n, FeedPostKind::Post, 0, "p"),
                arrival(3, 0),
                None,
                0,
            )
            .unwrap();
    }
    let mut receiver = store_with(feed);
    let mut rounds = 0;
    loop {
        let numbers = sender.offerable_numbers(&feed, 0);
        let missing = receiver.lacking(&feed, &numbers);
        if missing.is_empty() {
            break;
        }
        rounds += 1;
        assert!(missing.len() <= MAX_FEED_CATCHUP_ITEMS_PER_ROUND);
        for chunk in missing.chunks(MAX_GET_NUMBERS) {
            for offer in sender.offered(&feed, chunk, 0) {
                receiver
                    .ingest_with(
                        &offer.bytes,
                        arrival(offer.hops_left, offer.age_ms),
                        None,
                        0,
                    )
                    .unwrap();
            }
        }
    }
    assert_eq!(rounds, 3);
    assert_eq!(receiver.visible(&feed).len(), 60);
}

#[test]
fn corrections_arrive_after_their_targets_when_fetched_ascending() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut sender = store_with(feed);
    sender
        .ingest_with(
            &signed(&k, 1, FeedPostKind::Post, 0, "one"),
            arrival(3, 0),
            None,
            0,
        )
        .unwrap();
    sender
        .ingest_with(
            &signed(&k, 2, FeedPostKind::Post, 0, "two"),
            arrival(3, 0),
            None,
            0,
        )
        .unwrap();
    sender
        .ingest_with(
            &signed(&k, 3, FeedPostKind::Correction, 1, "one, fixed"),
            arrival(3, 0),
            None,
            0,
        )
        .unwrap();

    let mut receiver = store_with(feed);
    let mut wanted = receiver.lacking(&feed, &sender.offerable_numbers(&feed, 0));
    wanted.sort_unstable();
    for offer in sender.offered(&feed, &wanted, 0) {
        receiver
            .ingest_with(
                &offer.bytes,
                arrival(offer.hops_left, offer.age_ms),
                None,
                0,
            )
            .unwrap();
    }
    assert_eq!(receiver.visible(&feed)[0].text, "one, fixed");

    // The same correction arriving before its target is refused.
    let mut early = store_with(feed);
    let correction = signed(&k, 3, FeedPostKind::Correction, 1, "one, fixed");
    assert_eq!(
        early
            .ingest_with(&correction, arrival(3, 0), None, 0)
            .unwrap(),
        IngestOutcome::Ignored(IgnoreReason::TargetUnknown)
    );
}

#[test]
fn is_followed_bytes_checks_only_the_key_slot_without_verifying() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let store = store_with(feed);
    let bytes = sample(&k);
    assert!(store.is_followed_bytes(&bytes));
    let mut tampered = bytes.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    assert!(store.is_followed_bytes(&tampered), "no signature check");
    assert!(!store.is_followed_bytes(&[]));
    assert!(!store.is_followed_bytes(&[1]));
    assert!(
        !store.is_followed_bytes(&bytes[..32]),
        "no complete key slot"
    );

    let mut key_only = vec![1];
    key_only.extend_from_slice(feed.as_bytes());
    assert_eq!(key_only.len(), 33);
    assert!(store.is_followed_bytes(&key_only));

    let stranger = FeedPublicKey(key(8).public_bytes());
    let mut unfollowed = vec![1];
    unfollowed.extend_from_slice(stranger.as_bytes());
    unfollowed.extend(vec![0; 10_000]);
    assert!(!store.is_followed_bytes(&unfollowed));
    let mut long = vec![1];
    long.extend_from_slice(feed.as_bytes());
    long.extend(vec![0; 10_000]);
    assert!(store.is_followed_bytes(&long));
}

#[test]
fn age_prune_drops_expired_items_with_the_same_floor_bookkeeping() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    let short = |n, kind, target, text| signed_with_lifetime(&k, n, kind, target, text, 2000);
    let long = |n, kind, target, text| signed_with_lifetime(&k, n, kind, target, text, DAY);
    store
        .ingest_with(
            &short(1, FeedPostKind::Post, 0, "gone"),
            arrival(3, 0),
            None,
            0,
        )
        .unwrap();
    store
        .ingest_with(
            &long(2, FeedPostKind::Post, 0, "kept"),
            arrival(3, 0),
            None,
            0,
        )
        .unwrap();
    // A correction with a short lifetime for post 2.
    assert_eq!(
        store
            .ingest_with(
                &short(3, FeedPostKind::Correction, 2, "kept, fixed"),
                arrival(3, 0),
                None,
                0
            )
            .unwrap(),
        IngestOutcome::Corrected
    );
    store
        .ingest_with(
            &long(4, FeedPostKind::Post, 0, "retracted"),
            arrival(3, 0),
            None,
            0,
        )
        .unwrap();
    // A short-lived retraction marker for post 4.
    assert_eq!(
        store
            .ingest_with(
                &short(5, FeedPostKind::Retraction, 4, ""),
                arrival(3, 0),
                None,
                0
            )
            .unwrap(),
        IngestOutcome::Retracted
    );

    store.age_prune(1999);
    let before: Vec<(u64, String)> = store
        .visible(&feed)
        .into_iter()
        .map(|post| (post.number, post.text))
        .collect();
    assert_eq!(
        before,
        vec![(1, "gone".to_owned()), (2, "kept, fixed".to_owned())]
    );

    store.age_prune(2000);
    let after = store.visible(&feed);
    assert_eq!(after.len(), 1);
    assert_eq!((after[0].number, after[0].text.as_str()), (2, "kept"));
    assert!(!after[0].corrected, "an expired correction is cleared");
    assert!(store.feeds[&feed].tombstones.is_empty());
    // Only the dropped post raised the floor; the dropped marker did not.
    assert_eq!(store.export(2000)[0].floor, 1);
    // Export does not drop items itself: one past its lifetime makes restore fail
    // until age_prune runs first.
    let mut unpruned = store_with(feed);
    unpruned
        .ingest_with(
            &short(9, FeedPostKind::Post, 0, "late"),
            arrival(3, 0),
            None,
            0,
        )
        .unwrap();
    assert!(FeedStore::restore(unpruned.export(2000), 2000).is_err());
    unpruned.age_prune(2000);
    assert!(FeedStore::restore(unpruned.export(2000), 2000).is_ok());
    // Post 1 is refused now, like a cap eviction.
    assert_eq!(
        store
            .ingest_with(
                &short(1, FeedPostKind::Post, 0, "gone"),
                arrival(0, 0),
                None,
                2000
            )
            .unwrap(),
        IngestOutcome::Ignored(IgnoreReason::NoReach)
    );
    assert_eq!(
        store
            .ingest_with(
                &short(1, FeedPostKind::Post, 0, "gone"),
                arrival(3, 0),
                None,
                2000
            )
            .unwrap(),
        IngestOutcome::Ignored(IgnoreReason::BelowWindow)
    );
}

#[test]
fn discard_items_keeps_the_follow_list_and_forgets_everything_else() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let other = feed_key(8);
    let mut store = store_with(feed);
    store.follow(other).unwrap();
    for n in 1..=65 {
        store
            .ingest(&signed(&k, n, FeedPostKind::Post, 0, "p"), None)
            .unwrap();
    }
    store
        .ingest(&signed(&k, 2, FeedPostKind::Post, 0, "forged"), None)
        .unwrap();
    assert_eq!(store.conflicts(&feed), vec![2]);
    let followed = store.followed();

    store.discard_items();
    assert_eq!(store.followed(), followed);
    assert!(store.visible(&feed).is_empty());
    assert!(store.conflicts(&feed).is_empty());
    assert_eq!(store.export(0)[0].floor, 0);
    assert_eq!(
        store
            .ingest(&signed(&k, 1, FeedPostKind::Post, 0, "p"), None)
            .unwrap(),
        IngestOutcome::Stored,
        "floor and markers are gone too"
    );
}

#[test]
fn export_and_restore_keep_hops_and_current_age() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let mut store = store_with(feed);
    store
        .ingest_with(&sample(&k), arrival(3, 50), None, 100)
        .unwrap();
    // Arrived with age 50 at monotonic 100: at 600 the age is 550.
    let exported = store.export(600);
    assert_eq!(exported[0].items[0].hops, 2);
    assert_eq!(exported[0].items[0].age_ms, 550);
    let restored = FeedStore::restore(exported, 1000).unwrap();
    assert_eq!(restored.export(1000)[0].items[0].age_ms, 550);
    assert_eq!(restored.export(1500)[0].items[0].age_ms, 1050);
    assert_eq!(restored.offered(&feed, &[1], 1500)[0].hops_left, 2);
}

#[test]
fn restore_rejects_hops_beyond_the_reach_and_items_past_their_lifetime() {
    let k = key(7);
    let feed = FeedPublicKey(k.public_bytes());
    let bytes = signed_with_lifetime(&k, 1, FeedPostKind::Post, 0, "x", 2000);
    let with_item = |hops: u8, age_ms: u64| {
        FeedStore::restore(
            vec![ExportedFeed {
                key: feed,
                floor: 0,
                items: vec![ExportedItem {
                    bytes: bytes.clone(),
                    hops,
                    age_ms,
                }],
                conflicts: vec![],
            }],
            0,
        )
    };
    assert!(with_item(MAX_FEED_HOPS - 1, 1999).is_ok());
    // A publisher's own item stores its reach, which may be MAX_FEED_HOPS; larger is refused.
    assert!(with_item(MAX_FEED_HOPS, 0).is_ok());
    assert!(with_item(MAX_FEED_HOPS + 1, 0).is_err());
    assert!(with_item(u8::MAX, 0).is_err());
    assert!(with_item(0, 2000).is_err());
    assert!(with_item(0, u64::MAX).is_err());
}

#[test]
fn discard_items_except_and_prune_feed_touch_only_their_own_feed() {
    let own_key = key(7);
    let other_key = key(8);
    let own = FeedPublicKey(own_key.public_bytes());
    let other = FeedPublicKey(other_key.public_bytes());
    let lifetime = 2000;
    let mut store = FeedStore::new();
    store.follow(own).unwrap();
    store.follow(other).unwrap();
    store
        .ingest_with(
            &signed_with_lifetime(&own_key, 1, FeedPostKind::Post, 0, "own", lifetime),
            arrival(3, 0),
            None,
            0,
        )
        .unwrap();
    store
        .ingest_with(
            &signed_with_lifetime(&other_key, 1, FeedPostKind::Post, 0, "other", lifetime),
            arrival(3, 0),
            None,
            0,
        )
        .unwrap();

    store.discard_items_except(&own);
    assert_eq!(
        store.visible(&own).len(),
        1,
        "the kept feed keeps its items"
    );
    assert!(
        store.visible(&other).is_empty(),
        "the other feed is cleared"
    );
    assert_eq!(store.followed().len(), 2, "both feeds stay followed");

    store
        .ingest_with(
            &signed_with_lifetime(&other_key, 1, FeedPostKind::Post, 0, "other", lifetime),
            arrival(3, 0),
            None,
            0,
        )
        .unwrap();
    // Before the signed expiry nothing is removed; at the expiry only the named feed's items go.
    store.prune_feed(&own, PUB + lifetime - 1);
    assert_eq!(store.visible(&own).len(), 1);
    store.prune_feed(&own, PUB + lifetime);
    assert!(
        store.visible(&own).is_empty(),
        "the named feed expires its item"
    );
    assert_eq!(store.visible(&other).len(), 1, "other feeds are untouched");
}
