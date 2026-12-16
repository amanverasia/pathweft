//! Mailbox invite cards and invite-secret hashing (`docs/mailbox-invites-spec.md`).
//!
//! Card format:
//! `pathweft:mailbox-invite/1/<128-hex relay_public_key>/<32-hex invite_secret>/<4-hex checksum>[/<socket_addr>]`

use crate::{Error, NodeId, PublicKey};
use sha2::{Digest, Sha256};
use std::{fmt, net::SocketAddr, str::FromStr};
use zeroize::Zeroizing;

pub const INVITE_CARD_PREFIX: &str = "pathweft:mailbox-invite/1/";
pub const MAX_INVITE_CARD_CHARS: usize = 264;
pub const INVITE_SECRET_BYTES: usize = 16;
pub const INVITE_ID_BYTES: usize = 8;
pub const MAX_NOTE_CHARS: usize = 32;

const CARD_DOMAIN: &[u8] = b"pathweft/mailbox-invite-card/v1\0";
const SECRET_DOMAIN: &[u8] = b"pathweft/mailbox-invite/secret/v1\0";

/// A one-time mailbox invite card carrying a pinned relay key, a 128-bit bearer
/// secret, and an optional canonical IPv4/IPv6 socket address.
#[derive(Clone, PartialEq, Eq)]
pub struct InviteCard {
    pub relay_key: PublicKey,
    pub secret: Zeroizing<[u8; INVITE_SECRET_BYTES]>,
    pub address: Option<SocketAddr>,
}

impl fmt::Debug for InviteCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InviteCard")
            .field("relay_key", &self.relay_key)
            .field("secret", &"<redacted>")
            .field("address", &self.address)
            .finish()
    }
}

fn is_lower_hex(text: &str, expected_len: usize) -> bool {
    text.len() == expected_len
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Validates a canonical `SocketAddr`: rejects port `0`, unspecified IPs (`0.0.0.0`,
/// `::`), and non-zero IPv6 `scope_id`.
pub fn validate_canonical_socket_addr(addr: SocketAddr) -> Result<(), Error> {
    if addr.port() == 0 {
        return Err(Error::InvalidInvite("socket address port must not be zero"));
    }
    if addr.ip().is_unspecified() {
        return Err(Error::InvalidInvite(
            "socket address must not be unspecified",
        ));
    }
    if let SocketAddr::V6(v6) = addr
        && v6.scope_id() != 0
    {
        return Err(Error::InvalidInvite(
            "IPv6 socket address scope_id must be zero",
        ));
    }
    Ok(())
}

/// Validates a relay-local invite note (`1..=32` ASCII letters, digits, `_`, or `-`).
pub fn valid_invite_note(note: &str) -> bool {
    (1..=MAX_NOTE_CHARS).contains(&note.len())
        && note
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

/// Domain-separated hash stored on the relay instead of the raw `invite_secret`.
pub fn invite_secret_hash(relay_node_id: NodeId, secret: &[u8; INVITE_SECRET_BYTES]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(SECRET_DOMAIN);
    hash.update(relay_node_id.0);
    hash.update(secret);
    hash.finalize().into()
}

/// Generates a fresh 128-bit non-zero invite secret from libsodium's CSPRNG.
pub fn random_invite_secret() -> Zeroizing<[u8; INVITE_SECRET_BYTES]> {
    let mut secret = Zeroizing::new([0_u8; INVITE_SECRET_BYTES]);
    loop {
        crate::crypto::random_fill(&mut secret[..]);
        if *secret != [0_u8; INVITE_SECRET_BYTES] {
            return secret;
        }
    }
}

/// Generates a 16-character lowercase hex local invite handle independent of the secret.
pub fn random_invite_id() -> String {
    let mut bytes = [0_u8; INVITE_ID_BYTES];
    crate::crypto::random_fill(&mut bytes);
    hex::encode(bytes)
}

fn card_checksum(
    relay_key: &PublicKey,
    secret: &[u8; INVITE_SECRET_BYTES],
    address: Option<SocketAddr>,
) -> String {
    let mut hash = Sha256::new();
    hash.update(CARD_DOMAIN);
    hash.update(relay_key.to_bytes());
    hash.update(secret);
    if let Some(addr) = address {
        hash.update(addr.to_string().as_bytes());
    }
    hex::encode(&hash.finalize()[..2])
}

impl InviteCard {
    /// Constructs a validated invite card, rejecting an all-zero secret or invalid address.
    pub fn new(
        relay_key: PublicKey,
        secret: Zeroizing<[u8; INVITE_SECRET_BYTES]>,
        address: Option<SocketAddr>,
    ) -> Result<Self, Error> {
        if *secret == [0_u8; INVITE_SECRET_BYTES] {
            return Err(Error::InvalidInvite("invite secret must not be all zero"));
        }
        if let Some(addr) = address {
            validate_canonical_socket_addr(addr)?;
        }
        Ok(Self {
            relay_key,
            secret,
            address,
        })
    }

    /// Parses invite card text strictly. Rejects unknown prefixes/versions, uppercase hex,
    /// non-canonical socket addresses, bad checksums, extra fields, and oversized inputs.
    pub fn parse(text: &str) -> Result<Self, Error> {
        if text.len() > MAX_INVITE_CARD_CHARS {
            return Err(Error::InvalidInvite("invite card is too long"));
        }
        if text.bytes().any(|b| b.is_ascii_whitespace()) {
            return Err(Error::InvalidInvite(
                "invite card must not contain whitespace",
            ));
        }
        let rest = text
            .strip_prefix(INVITE_CARD_PREFIX)
            .ok_or(Error::InvalidInvite(
                "not a version 1 Pathweft mailbox invite card",
            ))?;
        let mut parts = rest.split('/');
        let key_hex = parts.next().unwrap_or("");
        let secret_hex = parts
            .next()
            .ok_or(Error::InvalidInvite("missing invite secret"))?;
        let sum_hex = parts
            .next()
            .ok_or(Error::InvalidInvite("missing checksum"))?;
        let raw_addr = parts.next();
        if parts.next().is_some() {
            return Err(Error::InvalidInvite("too many fields"));
        }
        if !is_lower_hex(key_hex, 128) {
            return Err(Error::InvalidInvite(
                "relay public key must be 128 lowercase hex characters",
            ));
        }
        let relay_key: PublicKey = key_hex.parse()?;
        if !is_lower_hex(secret_hex, 32) {
            return Err(Error::InvalidInvite(
                "invite secret must be 32 lowercase hex characters",
            ));
        }
        let mut secret = Zeroizing::new([0_u8; INVITE_SECRET_BYTES]);
        hex::decode_to_slice(secret_hex, &mut secret[..])
            .map_err(|_| Error::InvalidInvite("invalid invite secret hex"))?;
        if *secret == [0_u8; INVITE_SECRET_BYTES] {
            return Err(Error::InvalidInvite("invite secret must not be all zero"));
        }
        if !is_lower_hex(sum_hex, 4) {
            return Err(Error::InvalidInvite(
                "checksum must be 4 lowercase hex characters",
            ));
        }
        let address = match raw_addr {
            Some(raw) => {
                if raw.is_empty() {
                    return Err(Error::InvalidInvite("empty socket address"));
                }
                let addr = SocketAddr::from_str(raw)
                    .map_err(|_| Error::InvalidInvite("invalid socket address"))?;
                validate_canonical_socket_addr(addr)?;
                if addr.to_string() != raw {
                    return Err(Error::InvalidInvite(
                        "socket address must be in canonical form",
                    ));
                }
                Some(addr)
            }
            None => None,
        };
        if sum_hex != card_checksum(&relay_key, &secret, address) {
            return Err(Error::InvalidInvite(
                "checksum mismatch (typo or damaged invite card)",
            ));
        }
        Ok(Self {
            relay_key,
            secret,
            address,
        })
    }
}

impl fmt::Display for InviteCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{INVITE_CARD_PREFIX}{}/{}/{}",
            self.relay_key,
            hex::encode(*self.secret),
            card_checksum(&self.relay_key, &self.secret, self.address)
        )?;
        if let Some(addr) = self.address {
            write!(f, "/{addr}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ContactCard, FeedCard, FeedPublicKey, Identity, SigningKey};

    // Vectors computed by scripts/mailbox_invite_reference.py (stdlib only).
    const SEED_SEQ: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const SEED_FF: &str = "00000000000000000000000000000000000000000000000000000000000000ff";
    const SECRET_A: &str = "00112233445566778899aabbccddeeff";
    const SECRET_B: &str = "ffeeddccbbaa99887766554433221100";

    const CARD_BARE: &str = "pathweft:mailbox-invite/1/753da42a5923b089e0b38d88aef2af409ee6395c89e854150bc50fca7aa9e73a7975258fc0570a908b0139bdf38b96eb0ee7c08ca510944925a9688a4f4399c0/00112233445566778899aabbccddeeff/0d8b";
    const HASH_A_SEQ: &str = "257e447d372e8db6a2d2faf3418d5cdf41bc916aad0d14b65ef3be9f5095d6fc";

    const CARD_IPV4: &str = "pathweft:mailbox-invite/1/753da42a5923b089e0b38d88aef2af409ee6395c89e854150bc50fca7aa9e73a7975258fc0570a908b0139bdf38b96eb0ee7c08ca510944925a9688a4f4399c0/00112233445566778899aabbccddeeff/3ab0/192.168.1.20:39001";

    const CARD_IPV6_COMPRESSED: &str = "pathweft:mailbox-invite/1/99613abe2ad5339f8b411a9bbe8b4331c8e132a5e2f28acfed27aedb2890d62a64cb5e63657228e649517be529f3780383a5e16bb8625e9a1f39e3144ec2fd35/ffeeddccbbaa99887766554433221100/dc4d/[2001:db8::1]:39001";
    const HASH_B_FF: &str = "acd134f4c5ab77de99f7bea9894e5b490c25fca9336ed550825cfdd5f3d56f3a";

    const CARD_IPV6_MAX: &str = "pathweft:mailbox-invite/1/99613abe2ad5339f8b411a9bbe8b4331c8e132a5e2f28acfed27aedb2890d62a64cb5e63657228e649517be529f3780383a5e16bb8625e9a1f39e3144ec2fd35/ffeeddccbbaa99887766554433221100/f8d6/[ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff]:65535";

    fn id_from(seed_hex: &str) -> Identity {
        let seed: [u8; 32] = hex::decode(seed_hex).unwrap().try_into().unwrap();
        Identity::from_seed(seed).unwrap()
    }

    fn secret_from(hex_str: &str) -> Zeroizing<[u8; INVITE_SECRET_BYTES]> {
        let bytes: [u8; INVITE_SECRET_BYTES] = hex::decode(hex_str).unwrap().try_into().unwrap();
        Zeroizing::new(bytes)
    }

    fn resign_card(
        relay_key: PublicKey,
        secret: Zeroizing<[u8; 16]>,
        raw_addr: Option<&str>,
    ) -> String {
        let mut hash = Sha256::new();
        hash.update(CARD_DOMAIN);
        hash.update(relay_key.to_bytes());
        hash.update(*secret);
        if let Some(addr) = raw_addr {
            hash.update(addr.as_bytes());
        }
        let sum = hex::encode(&hash.finalize()[..2]);
        let mut out = format!(
            "{INVITE_CARD_PREFIX}{relay_key}/{}/{sum}",
            hex::encode(*secret)
        );
        if let Some(addr) = raw_addr {
            out.push('/');
            out.push_str(addr);
        }
        out
    }

    #[test]
    fn reference_vectors_and_secret_hash_match_python_exactly() {
        let id_seq = id_from(SEED_SEQ);
        let id_ff = id_from(SEED_FF);
        let sec_a = secret_from(SECRET_A);
        let sec_b = secret_from(SECRET_B);

        assert_eq!(CARD_BARE.len(), 192);
        let bare = InviteCard::new(id_seq.public_key(), sec_a.clone(), None).unwrap();
        assert_eq!(bare.to_string(), CARD_BARE);
        assert_eq!(InviteCard::parse(CARD_BARE).unwrap(), bare);
        assert_eq!(
            hex::encode(invite_secret_hash(id_seq.id(), &sec_a)),
            HASH_A_SEQ
        );

        let ipv4 = InviteCard::new(
            id_seq.public_key(),
            sec_a,
            Some("192.168.1.20:39001".parse().unwrap()),
        )
        .unwrap();
        assert_eq!(ipv4.to_string(), CARD_IPV4);
        assert_eq!(InviteCard::parse(CARD_IPV4).unwrap(), ipv4);

        let ipv6 = InviteCard::new(
            id_ff.public_key(),
            sec_b.clone(),
            Some("[2001:db8::1]:39001".parse().unwrap()),
        )
        .unwrap();
        assert_eq!(ipv6.to_string(), CARD_IPV6_COMPRESSED);
        assert_eq!(InviteCard::parse(CARD_IPV6_COMPRESSED).unwrap(), ipv6);
        assert_eq!(
            hex::encode(invite_secret_hash(id_ff.id(), &sec_b)),
            HASH_B_FF
        );

        assert_eq!(CARD_IPV6_MAX.len(), 240);
        let max_v6 = InviteCard::new(
            id_ff.public_key(),
            sec_b,
            Some(
                "[ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff]:65535"
                    .parse()
                    .unwrap(),
            ),
        )
        .unwrap();
        assert_eq!(max_v6.to_string(), CARD_IPV6_MAX);
        assert_eq!(InviteCard::parse(CARD_IPV6_MAX).unwrap(), max_v6);
    }

    #[test]
    fn debug_redacts_secret_and_random_generators_work() {
        let card = InviteCard::parse(CARD_IPV4).unwrap();
        let dbg = format!("{card:?}");
        assert!(!dbg.contains(SECRET_A), "{dbg}");
        assert!(dbg.contains("<redacted>"), "{dbg}");

        let s1 = random_invite_secret();
        let s2 = random_invite_secret();
        assert_ne!(&*s1, &[0_u8; 16]);
        assert_ne!(s1, s2);

        let id1 = random_invite_id();
        let id2 = random_invite_id();
        assert!(is_lower_hex(&id1, 16));
        assert!(is_lower_hex(&id2, 16));
        assert_ne!(id1, id2);
    }

    #[test]
    fn strict_rejections_cover_every_invalid_card_rule() {
        let key = id_from(SEED_SEQ).public_key();
        let sec = secret_from(SECRET_A);

        // Zero secret refused on both new and parse (even with valid checksum).
        assert!(InviteCard::new(key, Zeroizing::new([0_u8; 16]), None).is_err());
        let zero_sec_card = resign_card(key, Zeroizing::new([0_u8; 16]), None);
        assert!(InviteCard::parse(&zero_sec_card).is_err());

        // Length > 264 refused before parsing.
        let oversized = format!("{CARD_BARE}/{}", "1".repeat(80));
        assert!(oversized.len() > MAX_INVITE_CARD_CHARS);
        assert!(InviteCard::parse(&oversized).is_err());

        // Checksum mismatch, wrong version, trailing slash, whitespace, extra segment, uppercase.
        assert!(InviteCard::parse(&CARD_BARE.replacen("/0d8b", "/0d8c", 1)).is_err());
        assert!(InviteCard::parse(&CARD_BARE.replacen("/1/", "/2/", 1)).is_err());
        assert!(InviteCard::parse(&format!("{CARD_BARE}/")).is_err());
        assert!(InviteCard::parse(&format!("{CARD_BARE} ")).is_err());
        assert!(InviteCard::parse(&format!(" {CARD_BARE}")).is_err());
        assert!(InviteCard::parse(&format!("{CARD_IPV4}/extra")).is_err());
        assert!(InviteCard::parse(&CARD_BARE.replace(SECRET_A, &SECRET_A.to_uppercase())).is_err());
        assert!(
            InviteCard::parse(&CARD_BARE.replacen(
                &key.to_string(),
                &key.to_string().to_uppercase(),
                1
            ))
            .is_err()
        );
        assert!(InviteCard::parse(&CARD_BARE.replacen("/0d8b", "/0D8B", 1)).is_err());

        // Bad relay key (all-zero X25519 or wrong length).
        let zero_x = format!("{}{}", "00".repeat(32), &key.to_string()[64..]);
        assert!(
            InviteCard::parse(&format!("{INVITE_CARD_PREFIX}{zero_x}/{SECRET_A}/0000")).is_err()
        );

        // Bad socket addresses even if checksum matches raw string.
        for bad_addr in [
            "192.168.1.20:0",
            "0.0.0.0:39001",
            "[::]:39001",
            "[fe80::1%1]:39001",
            "[2001:0db8::1]:39001",
            "[2001:DB8::1]:39001",
            "192.168.1.20",
            "relay.example:39001",
            " 192.168.1.20:39001",
        ] {
            let signed = resign_card(key, sec.clone(), Some(bad_addr));
            assert!(
                InviteCard::parse(&signed).is_err(),
                "expected rejection for address {bad_addr:?}"
            );
        }
    }

    #[test]
    fn invite_cards_are_isolated_from_contact_and_feed_cards() {
        let key = id_from(SEED_SEQ).public_key();
        let contact = ContactCard::new(key, Some("alice".into()))
            .unwrap()
            .to_string();
        let feed_key = FeedPublicKey::from_bytes(SigningKey::generate().unwrap().public_bytes());
        let feed = FeedCard::new(feed_key, Some("news".into()))
            .unwrap()
            .to_string();

        assert!(InviteCard::parse(&contact).is_err());
        assert!(InviteCard::parse(&feed).is_err());
        assert!(ContactCard::parse(CARD_BARE).is_err());
        assert!(ContactCard::parse(CARD_IPV6_MAX).is_err());
        assert!(FeedCard::parse(CARD_BARE).is_err());
        assert!(FeedCard::parse(CARD_IPV6_MAX).is_err());
    }

    #[test]
    fn valid_invite_notes_match_contact_name_rules() {
        assert!(valid_invite_note("friend_1-pi"));
        assert!(valid_invite_note(&"a".repeat(MAX_NOTE_CHARS)));
        assert!(!valid_invite_note(""));
        assert!(!valid_invite_note(&"a".repeat(MAX_NOTE_CHARS + 1)));
        assert!(!valid_invite_note("bad note"));
        assert!(!valid_invite_note("bad/note"));
    }
}
