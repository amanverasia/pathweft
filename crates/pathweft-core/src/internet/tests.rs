use super::{carrier::*, keys::*, records::*};
use crate::{Envelope, Identity, NodeId};
use uuid::Uuid;
use zeroize::Zeroizing;

#[test]
fn carrier_offsets_and_limits() {
    let mut e = Envelope {
        version: 1,
        id: Uuid::from_bytes([8; 16]),
        source: NodeId([2; 32]),
        destination: NodeId([3; 32]),
        remaining_hops: 16,
        nonce: [4; 24],
        ciphertext: vec![5; 16],
    };
    let min = encode_carrier(&e).unwrap();
    assert_eq!(min.len(), 125);
    assert_eq!(&min[..2], [1, 1]);
    assert_eq!(&min[2..18], [8; 16]);
    assert_eq!(&min[18..50], [2; 32]);
    assert_eq!(&min[50..82], [3; 32]);
    assert_eq!(min[82], 16);
    assert_eq!(&min[83..107], [4; 24]);
    assert_eq!(&min[107..109], [0, 16]);
    assert_eq!(&min[109..], [5; 16]);
    let body = Body::Data(min.clone());
    assert!(body.envelope(e.source, e.destination).is_ok());
    assert!(body.envelope(e.destination, e.source).is_err());
    for (i, n) in [(0, 2), (1, 2), (82, 17), (108, 15), (108, 17)] {
        let mut b = min.clone();
        b[i] = n;
        assert!(decode_carrier(&b).is_err())
    }
    let mut nil = min.clone();
    nil[2..18].fill(0);
    assert!(decode_carrier(&nil).is_err());
    let mut equal = min.clone();
    equal[18..50].fill(3);
    assert!(decode_carrier(&equal).is_err());
    for n in [0, 15, 8209] {
        e.ciphertext.resize(n, 0);
        assert!(encode_carrier(&e).is_err());
        let mut b = min.clone();
        b.resize(109 + n, 0);
        b[107..109].copy_from_slice(&(n as u16).to_be_bytes());
        assert!(decode_carrier(&b).is_err())
    }
    e.ciphertext = (0..8208).map(|i| i as u8).collect();
    let b = encode_carrier(&e).unwrap();
    assert_eq!(b.len(), 8317);
    for i in 0..b.len() {
        assert!(decode_carrier(&b[..i]).is_err())
    }
    let mut d = decode_carrier(&b).unwrap();
    assert_eq!(encode_carrier(&d).unwrap(), b);
    d.remaining_hops = 1;
    assert_eq!(carrier_packet_id(&d), carrier_packet_id(&e));
}
#[test]
fn transport_domains() {
    let master = TransportMasterSecret::restore(&[1; 32]);
    let a = NodeId([2; 32]);
    let b = NodeId([3; 32]);
    let (sk, pk) = master.derive(a, Purpose::Pairwise(b), 42).unwrap();
    // Independent RFC 5869 calculation with Python hmac.
    assert_eq!(
        hex::encode(*sk),
        "5f9c44f9e33c0397a0e4214b707030e4207e0f7e3ba59766e691be78948691b9"
    );
    for (owner, purpose, g) in [
        (a, Purpose::Pairwise(b), 43),
        (b, Purpose::Pairwise(a), 42),
        (a, Purpose::Invite(b.0), 42),
        (a, Purpose::StaticPilot, 42),
    ] {
        assert_ne!(master.derive(owner, purpose, g).unwrap().1, pk)
    }
    assert!(master.derive(a, Purpose::StaticPilot, 0).is_err());
}
fn identity(n: u8) -> Identity {
    Identity::from_seed([n; 32]).unwrap()
}
fn descriptor(a: &Identity, b: &Identity, n: u8) -> TransportDescriptor {
    TransportDescriptor {
        identity: a.public_key(),
        target: b.id(),
        mode: 1,
        generation: 1,
        sequence: 1,
        receiving_key: public_key(&[n; 32]).unwrap(),
        relays: vec!["wss://a.org/".into(), "wss://b.org/".into()],
        capabilities: 3,
        created: 1000,
        expires: 1000 + 30 * 86400,
    }
}
#[test]
fn descriptor_rules() {
    let a = identity(1);
    let b = identity(2);
    let mut d = descriptor(&a, &b, 3);
    let text = d.export(&a, 100).unwrap();
    let old = TransportDescriptor::import(&text, 100).unwrap();
    assert!(!d.advances(&old).unwrap());
    for time in [99, d.expires] {
        assert!(TransportDescriptor::import(&text, time).is_err())
    }
    assert!(TransportDescriptor::import(&(text + "="), 1000).is_err());
    assert!(d.sign(&b, 1000).is_err());
    let signed = d.sign(&a, 1000).unwrap();
    assert!(a.public_key().verify(
        b"pathweft/internet/descriptor/v1",
        &signed[..signed.len() - 64],
        signed[signed.len() - 64..].try_into().unwrap()
    ));
    for i in 0..signed.len() {
        let mut bad = signed.clone();
        bad[i] ^= 1;
        assert!(TransportDescriptor::decode(&bad, 1000).is_err())
    }
    let body = Body::Update(signed);
    assert!(body.update(a.public_key(), b.id(), 1000).is_ok());
    assert!(body.update(b.public_key(), a.id(), 1000).is_err());
    d.capabilities = 1;
    assert!(d.advances(&old).is_err());
    d.sequence += 1;
    assert!(d.advances(&old).unwrap());
    assert!(old.advances(&d).is_err());
    d.mode = 2;
    assert!(d.advances(&old).is_err());
    d.generation += 1;
    d.sequence = 1;
    assert!(d.advances(&old).unwrap());
    for change in 0..12 {
        let mut d = descriptor(&a, &b, 3);
        match change {
            0 => d.mode = 3,
            1 => d.sequence = 0,
            2 => d.generation = 0,
            3 => d.capabilities = 2,
            4 => d.capabilities = 5,
            5 => d.relays.reverse(),
            6 => d.relays.clear(),
            7 => d.relays[1] = d.relays[0].clone(),
            8 => d.expires += 1,
            9 => d.expires = d.created,
            10 => d.receiving_key = [255; 32],
            _ => d.relays = vec!["wss://a.org/".into(); 6],
        }
        assert!(d.sign(&a, 1000).is_err());
    }
}
#[test]
fn invitation_exchange() {
    let a = identity(1);
    let b = identity(2);
    let creator = descriptor(&a, &b, 3);
    let importer = descriptor(&b, &a, 4);
    for secret in [
        None,
        Some(Zeroizing::new([0; 32])),
        Some(Zeroizing::new([7; 32])),
    ] {
        let mut i = InternetInvite {
            identity: a.public_key(),
            invite_id: [8; 32],
            dedicated_inbox_key: public_key(&[9; 32]).unwrap(),
            relays: creator.relays.clone(),
            capabilities: 1,
            created: 1000,
            expires: 87400,
            secret,
        };
        let signed = i.sign(&a, 1000);
        if i.secret.as_ref().is_none_or(|s| s.iter().all(|&b| b == 0)) {
            assert!(signed.is_err());
            assert!(i.export(&a, 1000).is_err());
            continue;
        }
        let signed = signed.unwrap();
        let text = i.export(&a, 1000).unwrap();
        assert_eq!(
            InternetInvite::import(&text, 1000).unwrap().invite_id,
            i.invite_id
        );
        assert!(InternetInvite::import(&text, i.expires).is_err());
        assert!(InternetInvite::import(&"a".repeat(4097), 1000).is_err());
        i.expires += 1;
        assert!(i.sign(&a, 1000).is_err());
        let intro = Body::introduction(&signed, &importer.sign(&b, 1000).unwrap(), 1000).unwrap();
        let mut intro = Body::parse(&intro.encode()).unwrap();
        assert!(
            intro
                .verify_intro(&signed, importer.receiving_key, 1000)
                .unwrap()
                == importer
        );
        assert!(
            intro
                .verify_intro(&signed, creator.receiving_key, 1000)
                .is_err()
        );
        let reply = intro
            .approval(&creator.sign(&a, 1000).unwrap(), 1000)
            .unwrap();
        assert!(
            reply
                .verify_approval(&signed, &intro, b.id(), creator.receiving_key, 1000)
                .unwrap()
                == creator
        );
        assert!(
            reply
                .verify_approval(&signed, &intro, a.id(), creator.receiving_key, 1000)
                .is_err()
        );
        let Body::Introduction(bytes) = &mut intro else {
            panic!()
        };
        *bytes.last_mut().unwrap() ^= 1;
        assert!(
            intro
                .verify_intro(&signed, importer.receiving_key, 1000)
                .is_err()
        );
        assert!(
            reply
                .verify_approval(&signed, &intro, b.id(), creator.receiving_key, 1000)
                .is_err()
        );
    }
    for s in [
        "pw1.YQ",
        "pwd1.YR==",
        "pwi1.",
        "bad.YQ==",
        &format!("pwi1.{}", "A".repeat(2732)),
    ] {
        assert!(Body::parse(s).is_err())
    }
}
#[test]
fn relay_syntax() {
    for s in [
        "wss://a.org/",
        "wss://8.8.8.8:1/",
        "wss://[2606:4700:4700::1111]:65535/a/~b-_.",
    ] {
        assert!(canonical_relay(s), "{s}")
    }
    for s in [
        "ws://a.org/",
        "wss://A.org/",
        "wss://a.org",
        "wss://a.org:443/",
        "wss://a.org:0/",
        "wss://a.org:080/",
        "wss://a.org:65536/",
        "wss://a.org/a//b",
        "wss://a.org/..",
        "wss://a.org/%20",
        "wss://a.org/?x",
        "wss://a.org/#x",
        "wss://a@a.org/",
        "wss://localhost/",
        "wss://a.local/",
        "wss://a.internal/",
        "wss://127.1/",
        "wss://0177.0.0.1/",
        "wss://0x7f.0.0.1/",
        "wss://10.1.2.3/",
        "wss://192.168.1.1/",
        "wss://169.254.169.254/",
        "wss://[::1]/",
        "wss://[::ffff:8.8.8.8]/",
        "wss://[fe80::1%eth0]/",
        "wss://[2001:db8::1]/",
    ] {
        assert!(!canonical_relay(s), "{s}")
    }
}

#[test]
fn valid_signatures_do_not_override_record_syntax() {
    let a = identity(1);
    let d = descriptor(&a, &identity(2), 3);
    let mut raw = d.sign(&a, 1000).unwrap();
    raw.truncate(raw.len() - 64);
    for (offset, value) in [(0, 2), (97, 3), (146, 6), (147, 255), (149, b'W')] {
        let mut bad = raw.clone();
        bad[offset] = value;
        bad.extend(a.sign(b"pathweft/internet/descriptor/v1", &bad).unwrap());
        assert!(TransportDescriptor::decode(&bad, 1000).is_err());
    }
    let invite = InternetInvite {
        identity: a.public_key(),
        invite_id: [7; 32],
        dedicated_inbox_key: d.receiving_key,
        relays: d.relays,
        capabilities: 1,
        created: 1000,
        expires: 2000,
        secret: Some(Zeroizing::new([7; 32])),
    };
    let signed = invite.sign(&a, 1000).unwrap();
    let end = signed.len() - 64;
    for (offset, value) in [(0, 2), (end - 33, 0), (end - 33, 2)] {
        let mut bad = signed[..end].to_vec();
        bad[offset] = value;
        bad.extend(a.sign(b"pathweft/internet/invite/v1", &bad).unwrap());
        assert!(InternetInvite::decode(&bad, 1000).is_err());
    }
    let mut extra = signed[..end].to_vec();
    extra.push(0);
    extra.extend(a.sign(b"pathweft/internet/invite/v1", &extra).unwrap());
    assert!(InternetInvite::decode(&extra, 1000).is_err());
}
