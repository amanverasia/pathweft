//! NIP-01 event commitments and the E-82 NIP-59 profile.
use super::{Invalid, Result, keys::public_key, nip44, records::Body, require};
use crate::crypto::random_fill;
use k256::schnorr::{Signature, SigningKey, VerifyingKey};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

const J: u64 = 172800;
const W: u64 = 7 * 86400;
const S: u64 = 900;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    id: String,
    pubkey: String,
    created_at: u64,
    kind: u16,
    tags: Vec<Vec<String>>,
    content: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "signature"
    )]
    sig: Option<String>,
}
// Absent and null have different meanings. A rumor must omit the field.
fn signature<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}
fn json(value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|_| Invalid)
}
fn unhex<const N: usize>(s: &str) -> Result<[u8; N]> {
    require(s.len() == 2 * N && !s.bytes().any(|b| b.is_ascii_uppercase()))?;
    let mut out = [0; N];
    hex::decode_to_slice(s, &mut out).map_err(|_| Invalid)?;
    Ok(out)
}
impl Event {
    fn parse(s: &str) -> Result<Self> {
        require(s.len() <= 65536 && s.trim_start().starts_with('{'))?;
        serde_json::from_str(s).map_err(|_| Invalid)
    }
    fn digest(&self) -> Result<[u8; 32]> {
        Ok(Sha256::digest(json(&(
            0,
            &self.pubkey,
            self.created_at,
            self.kind,
            &self.tags,
            &self.content,
        ))?)
        .into())
    }
    fn new(
        key: &[u8; 32],
        created_at: u64,
        kind: u16,
        tags: Vec<Vec<String>>,
        content: String,
    ) -> Result<Self> {
        let mut e = Self {
            id: String::new(),
            pubkey: hex::encode(public_key(key)?),
            created_at,
            kind,
            tags,
            content,
            sig: None,
        };
        e.id = hex::encode(e.digest()?);
        Ok(e)
    }
    fn sign(&mut self, key: &[u8; 32], aux: &[u8; 32]) -> Result<()> {
        let sk = SigningKey::from_bytes(key).map_err(|_| Invalid)?;
        let sig = sk.sign_raw(&self.digest()?, aux).map_err(|_| Invalid)?;
        self.sig = Some(hex::encode(sig.to_bytes()));
        Ok(())
    }
    fn verify(&self, kind: u16, now: u64) -> Result<[u8; 32]> {
        let rumor = kind == 7997;
        let horizon = W + 2 * S + if rumor { 0 } else { J };
        require(
            self.kind == kind
                && (now.saturating_sub(horizon)..=now.saturating_add(S)).contains(&self.created_at),
        )?;
        let pk = unhex(&self.pubkey)?;
        let digest = self.digest()?;
        require(unhex::<32>(&self.id)? == digest)?;
        if rumor {
            require(self.sig.is_none())?
        } else {
            let bytes = unhex::<64>(self.sig.as_deref().ok_or(Invalid)?)?;
            let sig = Signature::try_from(bytes.as_slice()).map_err(|_| Invalid)?;
            VerifyingKey::from_bytes(&pk)
                .map_err(|_| Invalid)?
                .verify_raw(&digest, &sig)
                .map_err(|_| Invalid)?;
        }
        Ok(pk)
    }
}
fn tags(recipient: &[u8; 32]) -> Vec<Vec<String>> {
    vec![vec!["p".into(), hex::encode(recipient)]]
}
fn backdate(now: u64, rng: &mut impl FnMut(&mut [u8])) -> u64 {
    let count = (J + 1) as u32;
    loop {
        let mut bytes = [0; 4];
        rng(&mut bytes);
        let n = u32::from_be_bytes(bytes);
        if n < u32::MAX - u32::MAX % count {
            return now.saturating_sub((n % count).into());
        }
    }
}
fn layer(
    inner: &Event,
    key: &[u8; 32],
    recipient: &[u8; 32],
    now: u64,
    rng: &mut impl FnMut(&mut [u8]),
) -> Result<Event> {
    let (kind, tags) = if inner.kind == 13 {
        (1059, tags(recipient))
    } else {
        (13, vec![])
    };
    layer_as(inner, kind, tags, key, recipient, now, rng)
}
fn layer_as(
    inner: &Event,
    kind: u16,
    tags: Vec<Vec<String>>,
    key: &[u8; 32],
    recipient: &[u8; 32],
    now: u64,
    rng: &mut impl FnMut(&mut [u8]),
) -> Result<Event> {
    let mut nonce = [0; 32];
    rng(&mut nonce);
    let content = nip44::encrypt_with_nonce(
        &*nip44::conversation_key(key, recipient)?,
        &json(inner)?,
        &nonce,
    )?;
    let mut e = Event::new(key, backdate(now, rng), kind, tags, content)?;
    let mut aux = Zeroizing::new([0; 32]);
    rng(&mut aux[..]);
    e.sign(key, &aux)?;
    Ok(e)
}
pub struct Gift {
    pub id: [u8; 32],
    pub command: String,
    pub content_chars: usize,
}
impl Gift {
    pub fn fits(&self, command_bytes: usize, content_chars: usize) -> bool {
        self.command.len() <= command_bytes && self.content_chars <= content_chars
    }
    pub fn full_capacity(command_bytes: usize, content_chars: usize) -> bool {
        command_bytes >= 32768 && content_chars >= 28672
    }
    pub fn event_json(&self) -> Result<&str> {
        self.command
            .strip_prefix("[\"EVENT\",")
            .and_then(|s| s.strip_suffix(']'))
            .ok_or(Invalid)
    }
}
pub fn wrap(sender: &[u8; 32], recipient: &[u8; 32], body: &Body, now: u64) -> Result<Gift> {
    wrap_with_rng(sender, recipient, body, now, random_fill)
}
fn wrap_with_rng(
    sender: &[u8; 32],
    recipient: &[u8; 32],
    body: &Body,
    now: u64,
    mut rng: impl FnMut(&mut [u8]),
) -> Result<Gift> {
    let content = body.encode();
    Body::parse(&content)?;
    let rumor = Event::new(sender, now, 7997, vec![], content)?;
    let seal = layer(&rumor, sender, recipient, now, &mut rng)?;
    let mut ephemeral = Zeroizing::new([0; 32]);
    loop {
        rng(&mut ephemeral[..]);
        if public_key(&ephemeral).is_ok() {
            break;
        }
    }
    let outer = layer(&seal, &ephemeral, recipient, now, &mut rng)?;
    Ok(Gift {
        id: unhex(&outer.id)?,
        command: json(&("EVENT", &outer))?,
        content_chars: outer.content.len(),
    })
}
pub struct Opened {
    pub id: [u8; 32],
    pub author: [u8; 32],
    pub created_at: u64,
    pub body: Body,
}
/// Input is the outer event object extracted from a bounded relay message.
pub fn unwrap(recipient: &[u8; 32], event: &str, now: u64) -> Result<Opened> {
    let outer = Event::parse(event)?;
    require(outer.tags == tags(&public_key(recipient)?))?;
    let ephemeral = outer.verify(1059, now)?;
    let seal = Event::parse(&nip44::decrypt(
        &*nip44::conversation_key(recipient, &ephemeral)?,
        &outer.content,
    )?)?;
    require(seal.tags.is_empty())?;
    let author = seal.verify(13, now)?;
    let rumor = Event::parse(&nip44::decrypt(
        &*nip44::conversation_key(recipient, &author)?,
        &seal.content,
    )?)?;
    require(rumor.tags.is_empty() && rumor.verify(7997, now)? == author)?;
    let range = rumor.created_at.saturating_sub(J)..=rumor.created_at;
    require(range.contains(&seal.created_at) && range.contains(&outer.created_at))?;
    Ok(Opened {
        id: unhex(&outer.id)?,
        author,
        created_at: rumor.created_at,
        body: Body::parse(&rumor.content)?,
    })
}
fn validate_auth_inputs(relay: &str, challenge: &str) -> Result<()> {
    require(
        !relay.is_empty()
            && relay.len() <= 255
            && !relay.chars().any(char::is_control)
            && !challenge.is_empty()
            && challenge.len() <= 256
            && !challenge.chars().any(char::is_control),
    )
}
/// Sign a canonical NIP-42 AUTH event (`kind: 22242`) bound to `relay` and `challenge`.
pub fn sign_auth(key: &[u8; 32], relay: &str, challenge: &str, now: u64) -> Result<String> {
    validate_auth_inputs(relay, challenge)?;
    let mut e = Event::new(
        key,
        now,
        22242,
        vec![
            vec!["relay".into(), relay.into()],
            vec!["challenge".into(), challenge.into()],
        ],
        String::new(),
    )?;
    let mut aux = Zeroizing::new([0; 32]);
    random_fill(&mut aux[..]);
    e.sign(key, &aux)?;
    json(&e)
}
/// Verify a signed NIP-42 AUTH event for `relay` and `challenge`, returning its x-only pubkey.
pub fn verify_auth(event: &str, relay: &str, challenge: &str, now: u64) -> Result<[u8; 32]> {
    validate_auth_inputs(relay, challenge)?;
    let e = Event::parse(event)?;
    require(
        e.content.is_empty()
            && e.created_at.abs_diff(now) <= S
            && e.tags
                == vec![
                    vec!["relay".to_owned(), relay.to_owned()],
                    vec!["challenge".to_owned(), challenge.to_owned()],
                ],
    )?;
    e.verify(22242, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    const NOW: u64 = 1700000000;
    const A: [u8; 32] = [1; 32];
    const B: [u8; 32] = [2; 32];
    const E: [u8; 32] = [3; 32];
    fn recipient() -> [u8; 32] {
        public_key(&B).unwrap()
    }
    fn event(g: &Gift) -> &str {
        &g.command[9..g.command.len() - 1]
    }
    fn zero(b: &mut [u8]) {
        b.fill(0)
    }
    #[test]
    fn bip340_raw() {
        for row in include_str!("../../tests/fixtures/test-vectors.csv")
            .lines()
            .skip(1)
        {
            let c: Vec<_> = row.split(',').collect();
            let bytes = |i: usize| hex::decode(c[i]).unwrap();
            let msg = bytes(4);
            let sig = bytes(5);
            let ok = VerifyingKey::from_bytes(&bytes(2))
                .and_then(|pk| pk.verify_raw(&msg, &Signature::try_from(sig.as_slice())?))
                .is_ok();
            assert_eq!(ok, c[6] == "TRUE", "{}", c[0]);
            if !c[1].is_empty() {
                let key = SigningKey::from_bytes(&bytes(1)).unwrap();
                assert_eq!(
                    key.sign_raw(&msg, &bytes(3).try_into().unwrap())
                        .unwrap()
                        .to_bytes()
                        .as_slice(),
                    sig
                );
            }
        }
    }
    #[test]
    fn standard_example() {
        let b = unhex("e108399bd8424357a710b606ae0c13166d853d327e47a6e5e038197346bdbf45").unwrap();
        let outer = Event::parse(include_str!("../../tests/fixtures/nip59-example.json")).unwrap();
        let open = |e: Event| {
            let pk = e.verify(e.kind, e.created_at).unwrap();
            let key = nip44::conversation_key(&b, &pk).unwrap();
            Event::parse(&nip44::decrypt(&key, &e.content).unwrap()).unwrap()
        };
        let seal = open(outer);
        assert_eq!(seal.kind, 13);
        let rumor = open(seal);
        assert_eq!(rumor.kind, 1);
        assert_eq!(rumor.content, "Are you going to the party tonight?");
    }
    #[test]
    fn independent_wrap() {
        let opened = unwrap(
            &B,
            include_str!("../../tests/fixtures/nostr-tools.json"),
            NOW,
        )
        .unwrap();
        assert_eq!(opened.author, public_key(&A).unwrap());
        let g = wrap(&A, &recipient(), &opened.body, NOW).unwrap();
        let other = wrap(&A, &recipient(), &opened.body, NOW).unwrap();
        assert_ne!(
            Event::parse(event(&g)).unwrap().pubkey,
            Event::parse(event(&other)).unwrap().pubkey
        );
        assert_eq!(
            unwrap(&B, event(&g), NOW).unwrap().body.encode(),
            opened.body.encode()
        );
        assert!(unwrap(&A, event(&g), NOW).is_err());

        let verified: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/rust-gift-verified.json"))
                .unwrap();
        let det = deterministic_rust_gift();
        let det_outer = Event::parse(event(&det)).unwrap();
        assert_eq!(det_outer.id, verified["outer_id"].as_str().unwrap());
        assert_eq!(det_outer.pubkey, verified["outer_pubkey"].as_str().unwrap());
        assert_eq!(
            det_outer.sig.as_deref().unwrap(),
            verified["outer_sig"].as_str().unwrap()
        );
        let expected_event: Event = serde_json::from_value(verified["event"].clone()).unwrap();
        let expected_event_json = json(&expected_event).unwrap();
        assert_eq!(event(&det), expected_event_json);
        let roundtrip = unwrap(&B, &expected_event_json, NOW).unwrap();
        assert_eq!(roundtrip.author, public_key(&A).unwrap());
        assert_eq!(
            roundtrip.body.encode(),
            verified["rumor_content"].as_str().unwrap()
        );
        let Body::Data(raw_carrier) = roundtrip.body else {
            panic!("expected carrier data");
        };
        assert_eq!(
            hex::encode(raw_carrier),
            verified["carrier_hex"].as_str().unwrap()
        );
    }
    #[test]
    fn full_size_and_time_edges() {
        let mut step = 0;
        let gift = wrap_with_rng(&A, &recipient(), &Body::Data(vec![1; 8317]), NOW, |b| {
            step += 1;
            b.fill(step);
            if b.len() == 4 {
                b.copy_from_slice(&(if step == 2 { 0 } else { J as u32 }).to_be_bytes())
            }
        })
        .unwrap();
        let outer = Event::parse(event(&gift)).unwrap();
        assert_eq!(outer.created_at, NOW - J);
        let seal = Event::parse(
            &nip44::decrypt(
                &nip44::conversation_key(&B, &unhex(&outer.pubkey).unwrap()).unwrap(),
                &outer.content,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(seal.created_at, NOW);
        assert_eq!(seal.content.len(), 16476);
        assert_ne!(&seal.content[..40], &outer.content[..40]);
        let n = gift.command.len();
        let c = gift.content_chars;
        assert_eq!(c, 27396);
        assert_eq!(n, 27823);
        assert!(gift.fits(n, c) && !gift.fits(n - 1, c) && !gift.fits(n, c - 1));
        assert!(
            Gift::full_capacity(32768, 28672)
                && !Gift::full_capacity(32767, 28672)
                && !Gift::full_capacity(32768, 28671)
        );
        for t in [NOW - S, NOW + W + 2 * S] {
            assert!(unwrap(&B, event(&gift), t).is_ok())
        }
        for t in [NOW - S - 1, NOW + W + 2 * S + 1] {
            assert!(unwrap(&B, event(&gift), t).is_err())
        }
    }
    fn valid_carrier() -> Vec<u8> {
        let env = crate::Envelope {
            version: crate::VERSION,
            id: uuid::Uuid::from_bytes([1; 16]),
            source: crate::NodeId([2; 32]),
            destination: crate::NodeId([3; 32]),
            remaining_hops: 16,
            nonce: [4; 24],
            ciphertext: vec![5; 16],
        };
        super::super::carrier::encode_carrier(&env).unwrap()
    }
    fn deterministic_rust_gift() -> Gift {
        let mut step = 10u8;
        wrap_with_rng(&A, &recipient(), &Body::Data(valid_carrier()), NOW, |b| {
            b.fill(step);
            if b.len() == 4 {
                b.copy_from_slice(&0u32.to_be_bytes());
            }
            step = step.wrapping_add(1);
        })
        .unwrap()
    }
    #[test]
    fn rejects_validly_signed_profile_violations() {
        let valid_body = Body::Data(valid_carrier()).encode();
        assert_eq!(valid_carrier().len(), 125);
        for case in [None].into_iter().chain((0..15).map(Some)) {
            let mut rumor = Event::new(&A, NOW, 7997, vec![], valid_body.clone()).unwrap();
            match case {
                Some(0) => rumor.kind = 14,
                Some(1) => rumor.pubkey = hex::encode(recipient()),
                Some(2) => rumor.tags = tags(&B),
                Some(3) => rumor.content = "chat".into(),
                _ => (),
            }
            rumor.id = hex::encode(rumor.digest().unwrap());
            if case == Some(4) {
                rumor.sign(&A, &E).unwrap()
            }
            if case == Some(5) {
                // Keep valid Base64 & pw1. body so only the rumor digest check fails.
                let mut bytes = rumor.content.into_bytes();
                bytes[4] = if bytes[4] == b'A' { b'B' } else { b'A' };
                rumor.content = String::from_utf8(bytes).unwrap();
            }
            let mut seal = layer_as(&rumor, 13, vec![], &A, &recipient(), NOW, &mut zero).unwrap();
            match case {
                Some(6) => seal.tags = tags(&B),
                Some(7) => seal.created_at -= J + 1,
                Some(8) => seal.kind = 14,
                _ => (),
            }
            seal.id = hex::encode(seal.digest().unwrap());
            seal.sign(&A, &E).unwrap();
            if case == Some(9) {
                seal.sig = Some("00".repeat(64))
            }
            let mut outer = layer_as(
                &seal,
                1059,
                tags(&recipient()),
                &E,
                &recipient(),
                NOW,
                &mut zero,
            )
            .unwrap();
            match case {
                Some(10) => outer.kind = 21059,
                Some(11) => outer.tags.clear(),
                Some(12) => outer.tags.extend(tags(&recipient())),
                Some(13) => outer.created_at += 1,
                _ => (),
            }
            outer.id = hex::encode(outer.digest().unwrap());
            outer.sign(&E, &A).unwrap();
            if case == Some(14) {
                outer.sig = Some("00".repeat(64))
            }
            let res = unwrap(&B, &json(&outer).unwrap(), NOW);
            if let Some(n) = case {
                assert!(res.is_err(), "case {n}");
            } else {
                let opened = res.unwrap();
                let Body::Data(raw) = opened.body else {
                    panic!("expected carrier data");
                };
                super::super::carrier::decode_carrier(&raw).unwrap();
            }
        }
    }
    #[test]
    fn strict_json() {
        let s = include_str!("../../tests/fixtures/nostr-tools.json");
        for extra in [
            r#""kind":1059,"#,
            r#""extra":[],"#,
            r#""sig":null,"#,
            r#""tags":[[[[[[[[[[]]]]]]]]]],"#,
        ] {
            assert!(Event::parse(&s.replacen('{', &format!("{{{extra}"), 1)).is_err())
        }
    }
    #[test]
    fn nip42_auth_sign_and_verify() {
        let relay = "wss://relay.example/";
        let challenge = "fresh-challenge-token";
        let signed = sign_auth(&A, relay, challenge, NOW).unwrap();
        let pk = verify_auth(&signed, relay, challenge, NOW).unwrap();
        assert_eq!(pk, public_key(&A).unwrap());
        assert!(verify_auth(&signed, "wss://other.example/", challenge, NOW).is_err());
        assert!(verify_auth(&signed, relay, "wrong-challenge", NOW).is_err());
        assert!(verify_auth(&signed, relay, challenge, NOW + S + 1).is_err());

        let long_relay = format!("wss://{}.example/", "a".repeat(250));
        let long_challenge = "c".repeat(257);
        for (bad_relay, bad_challenge) in [
            ("", challenge),
            (long_relay.as_str(), challenge),
            ("wss://relay.example/\n", challenge),
            ("wss://relay.example/\0", challenge),
            (relay, ""),
            (relay, long_challenge.as_str()),
            (relay, "bad\rchallenge"),
            (relay, "bad\nchallenge"),
        ] {
            assert!(
                sign_auth(&A, bad_relay, bad_challenge, NOW).is_err(),
                "sign_auth should reject ({bad_relay:?}, {bad_challenge:?})"
            );
            let mut e = Event::new(
                &A,
                NOW,
                22242,
                vec![
                    vec!["relay".into(), bad_relay.into()],
                    vec!["challenge".into(), bad_challenge.into()],
                ],
                String::new(),
            )
            .unwrap();
            e.sign(&A, &E).unwrap();
            assert!(
                verify_auth(&json(&e).unwrap(), bad_relay, bad_challenge, NOW).is_err(),
                "verify_auth should reject ({bad_relay:?}, {bad_challenge:?})"
            );
        }
    }
}
