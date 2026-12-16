use super::*;
use crate::random_secret;
use serde::Deserialize;

#[derive(Deserialize)]
struct VectorFile {
    version: u8,
    cases: Vec<VectorCase>,
}

#[derive(Deserialize)]
struct VectorCase {
    name: String,
    i_seed: String,
    r_seed: String,
    i_public: String,
    r_public: String,
    i_public_relay: bool,
    r_public_relay: bool,
    sk_i: String,
    sk_r: String,
    msg1: String,
    msg2: String,
    msg3: String,
    k_i2r: String,
    k_r2i: String,
    k_i2r_epoch1: String,
    rekey_after_records: u64,
    records: Vec<VectorRecord>,
}

#[derive(Deserialize)]
struct VectorRecord {
    direction: String,
    kind: String,
    payload: String,
    wire: String,
}

fn decode_hex_array<const N: usize>(text: &str) -> [u8; N] {
    hex::decode(text)
        .expect("valid hex")
        .try_into()
        .expect("exact array len")
}

fn secret(label: &str) -> [u8; 32] {
    Sha256::digest(label.as_bytes()).into()
}

fn id_from_tag(tag: &str) -> Identity {
    Identity::from_seed(secret(tag)).expect("non-zero seed")
}

#[test]
fn direct_contact_probe_is_private_and_only_valid_on_the_original_link() {
    let a = id_from_tag("phone a");
    let b = id_from_tag("phone b");
    let other = id_from_tag("transit");
    let here = LinkBinding::for_test(1);
    let elsewhere = LinkBinding::for_test(2);
    let pin = |id| (id == a.id()).then(|| a.public_key());
    let probe = here.contact_probe(&a, b.public_key(), false).unwrap();
    assert!(other.open_anonymous(&probe).is_err());
    assert!(elsewhere.open_contact_probe(&b, &probe, pin).is_err());
    assert!(here.open_contact_probe(&b, &probe, |_| None).is_err());
    assert_eq!(
        here.open_contact_probe(&b, &probe, pin).unwrap(),
        (a.public_key(), false)
    );
    let reply = here.contact_probe(&b, a.public_key(), true).unwrap();
    assert_eq!(
        here.open_contact_probe(&a, &reply, |_| Some(b.public_key()))
            .unwrap(),
        (b.public_key(), true)
    );
}

fn config_for<'a>(
    id: Option<&'a Identity>,
    public_relay: bool,
    expected_peer: Option<PublicKey>,
) -> LinkAuthConfig<'a> {
    LinkAuthConfig {
        identity: id,
        public_relay,
        expected_peer,
    }
}

fn handshake_pair(
    i_cfg: LinkAuthConfig<'_>,
    r_cfg: LinkAuthConfig<'_>,
    sk_i: [u8; 32],
    sk_r: [u8; 32],
) -> (
    LinkSession,
    LinkSession,
    Option<PublicKey>,
    Option<PublicKey>,
) {
    let (i_hs, msg1) = InitiatorHandshake::start(i_cfg, sk_i).unwrap();
    let (r_hs, msg2) = ResponderHandshake::accept(r_cfg, &msg1, sk_r).unwrap();
    let (i_sess, msg3, r_peer) = i_hs.finish(&msg2).unwrap();
    let (r_sess, i_peer) = r_hs.finish(&msg3).unwrap();
    (i_sess, r_sess, r_peer, i_peer)
}

fn assert_no_identity_leak(wire: &[u8], identities: &[&Identity]) {
    for id in identities {
        let pk = id.public_key().to_bytes();
        let nid = id.id().0;
        for chunk in pk.windows(8).chain(nid.windows(8)) {
            assert!(
                !wire.windows(8).any(|w| w == chunk),
                "leaked static key/node_id bytes onto handshake wire"
            );
        }
    }
}

#[test]
fn matches_independent_python_reference_vectors() {
    let raw = include_str!("../tests/vectors/protected_links_v1.json");
    let vf: VectorFile = serde_json::from_str(raw).expect("valid vector JSON");
    assert_eq!(vf.version, 1);
    assert_eq!(vf.cases.len(), 4);

    for case in &vf.cases {
        let i_id = Identity::from_seed(decode_hex_array(&case.i_seed)).unwrap();
        let r_id = Identity::from_seed(decode_hex_array(&case.r_seed)).unwrap();
        assert_eq!(
            i_id.public_key().to_string(),
            case.i_public,
            "{}",
            case.name
        );
        assert_eq!(
            r_id.public_key().to_string(),
            case.r_public,
            "{}",
            case.name
        );

        let sk_i: [u8; 32] = decode_hex_array(&case.sk_i);
        let sk_r: [u8; 32] = decode_hex_array(&case.sk_r);

        let i_cfg = config_for(
            case.i_public_relay.then_some(&i_id),
            case.i_public_relay,
            case.r_public_relay.then_some(r_id.public_key()),
        );
        let r_cfg = config_for(
            case.r_public_relay.then_some(&r_id),
            case.r_public_relay,
            case.i_public_relay.then_some(i_id.public_key()),
        );

        let (i_hs, msg1) = InitiatorHandshake::start(i_cfg, sk_i).unwrap();
        assert_eq!(hex::encode(msg1), case.msg1, "{} msg1", case.name);

        let (r_hs, msg2) = ResponderHandshake::accept(r_cfg, &msg1, sk_r).unwrap();
        assert_eq!(hex::encode(msg2), case.msg2, "{} msg2", case.name);

        let (mut i_sess, msg3, r_peer) = i_hs.finish(&msg2).unwrap();
        assert_eq!(hex::encode(msg3), case.msg3, "{} msg3", case.name);
        assert_eq!(
            r_peer,
            case.r_public_relay.then_some(r_id.public_key()),
            "{} r_peer",
            case.name
        );

        let (mut r_sess, i_peer) = r_hs.finish(&msg3).unwrap();
        assert_eq!(
            i_peer,
            case.i_public_relay.then_some(i_id.public_key()),
            "{} i_peer",
            case.name
        );

        assert_eq!(hex::encode(i_sess.send_key_for_test()), case.k_i2r);
        assert_eq!(hex::encode(i_sess.recv_key_for_test()), case.k_r2i);
        assert_eq!(hex::encode(r_sess.recv_key_for_test()), case.k_i2r);
        assert_eq!(hex::encode(r_sess.send_key_for_test()), case.k_r2i);

        i_sess.set_rekey_thresholds_for_test(case.rekey_after_records, REKEY_AFTER_BYTES);

        // Record 0: I -> R DATA #1
        let pt1 = hex::decode(&case.records[0].payload).unwrap();
        let batch1 = i_sess.seal_data(&pt1).unwrap();
        assert_eq!(batch1.len(), 1);
        assert_eq!(hex::encode(&batch1[0]), case.records[0].wire);
        assert_eq!(
            r_sess.open_wire_record(&batch1[0]).unwrap(),
            LinkEvent::Data(pt1)
        );

        // Record 1: R -> I DATA #1
        let pt_r1 = hex::decode(&case.records[1].payload).unwrap();
        let batch_r1 = r_sess.seal_data(&pt_r1).unwrap();
        assert_eq!(batch_r1.len(), 1);
        assert_eq!(hex::encode(&batch_r1[0]), case.records[1].wire);
        assert_eq!(
            i_sess.open_wire_record(&batch_r1[0]).unwrap(),
            LinkEvent::Data(pt_r1)
        );

        // Records 2 & 3: I -> R DATA #2 triggers REKEY
        assert_eq!(case.records[2].kind, "data");
        assert_eq!(case.records[3].kind, "rekey");
        let pt2 = hex::decode(&case.records[2].payload).unwrap();
        let batch2 = i_sess.seal_data(&pt2).unwrap();
        assert_eq!(batch2.len(), 2);
        assert_eq!(hex::encode(&batch2[0]), case.records[2].wire);
        assert_eq!(hex::encode(&batch2[1]), case.records[3].wire);
        assert_eq!(hex::encode(i_sess.send_key_for_test()), case.k_i2r_epoch1);
        assert_eq!(i_sess.send_epoch(), 1);
        assert_eq!(
            r_sess.open_wire_record(&batch2[0]).unwrap(),
            LinkEvent::Data(pt2)
        );
        assert_eq!(
            r_sess.open_wire_record(&batch2[1]).unwrap(),
            LinkEvent::Rekeyed
        );
        assert_eq!(hex::encode(r_sess.recv_key_for_test()), case.k_i2r_epoch1);
        assert_eq!(r_sess.recv_epoch(), 1);

        // Record 4: I -> R DATA #3 (epoch 1)
        assert_eq!(case.records[4].direction, "i_to_r");
        let pt3 = hex::decode(&case.records[4].payload).unwrap();
        let batch3 = i_sess.seal_data(&pt3).unwrap();
        assert_eq!(batch3.len(), 1);
        assert_eq!(hex::encode(&batch3[0]), case.records[4].wire);
        assert_eq!(
            r_sess.open_wire_record(&batch3[0]).unwrap(),
            LinkEvent::Data(pt3)
        );

        // Record 5: I -> R CLOSE (epoch 1)
        assert_eq!(case.records[5].kind, "close");
        let close_wire = i_sess.seal_close().unwrap();
        assert_eq!(close_wire.len(), 19);
        assert_eq!(hex::encode(&close_wire), case.records[5].wire);
        assert_eq!(
            r_sess.open_wire_record(&close_wire).unwrap(),
            LinkEvent::Closed
        );
        assert!(r_sess.is_peer_closed());
    }
}

#[test]
fn all_four_role_combos_and_personal_anonymity() {
    let i_id = id_from_tag("link/role/i");
    let r_id = id_from_tag("link/role/r");

    for (i_rel, r_rel) in [(false, false), (false, true), (true, false), (true, true)] {
        let i_cfg = config_for(Some(&i_id), i_rel, r_rel.then_some(r_id.public_key()));
        let r_cfg = config_for(Some(&r_id), r_rel, i_rel.then_some(i_id.public_key()));
        let (mut i_sess, mut r_sess, r_peer, i_peer) =
            handshake_pair(i_cfg, r_cfg, *random_secret(), *random_secret());
        assert_eq!(r_peer, r_rel.then_some(r_id.public_key()));
        assert_eq!(i_peer, i_rel.then_some(i_id.public_key()));

        let req = i_sess.seal_data(b"ping").unwrap();
        assert_eq!(
            r_sess.open_wire_record(&req[0]).unwrap(),
            LinkEvent::Data(b"ping".to_vec())
        );
        let rep = r_sess.seal_data(b"pong").unwrap();
        assert_eq!(
            i_sess.open_wire_record(&rep[0]).unwrap(),
            LinkEvent::Data(b"pong".to_vec())
        );
    }

    // Even when Identity is passed with public_relay = false, wire transcripts must differ per
    // connection and contain zero bytes of either device's PublicKey or NodeId.
    let i_cfg = config_for(Some(&i_id), false, None);
    let r_cfg = config_for(Some(&r_id), false, None);

    let (i1, m1_a) = InitiatorHandshake::start(i_cfg, secret("anon/i/1")).unwrap();
    let (r1, m2_a) = ResponderHandshake::accept(r_cfg, &m1_a, secret("anon/r/1")).unwrap();
    let (_, m3_a, peer_r_a) = i1.finish(&m2_a).unwrap();
    let (_, peer_i_a) = r1.finish(&m3_a).unwrap();
    assert_eq!(peer_r_a, None);
    assert_eq!(peer_i_a, None);

    let (i2, m1_b) = InitiatorHandshake::start(i_cfg, secret("anon/i/2")).unwrap();
    let (r2, m2_b) = ResponderHandshake::accept(r_cfg, &m1_b, secret("anon/r/2")).unwrap();
    let (_, m3_b, _) = i2.finish(&m2_b).unwrap();
    let _ = r2.finish(&m3_b).unwrap();

    assert_ne!(m1_a, m1_b);
    assert_ne!(m2_a, m2_b);
    assert_ne!(m3_a, m3_b);

    let mut wire_a = Vec::new();
    wire_a.extend_from_slice(&m1_a);
    wire_a.extend_from_slice(&m2_a);
    wire_a.extend_from_slice(&m3_a);
    assert_no_identity_leak(&wire_a, &[&i_id, &r_id]);
}

#[test]
fn expected_peer_and_missing_identity_checks() {
    let real_r = id_from_tag("link/pin/real-r");
    let wrong_r = id_from_tag("link/pin/wrong-r");
    let real_i = id_from_tag("link/pin/real-i");

    // public_relay = true without identity fails cleanly.
    let missing_cfg = LinkAuthConfig {
        identity: None,
        public_relay: true,
        expected_peer: None,
    };
    assert_eq!(
        InitiatorHandshake::start(missing_cfg, secret("m/1")).err(),
        Some(LinkError::MissingIdentity)
    );
    let (_, msg1_ok) =
        InitiatorHandshake::start(LinkAuthConfig::anonymous(None), secret("m/2")).unwrap();
    assert_eq!(
        ResponderHandshake::accept(missing_cfg, &msg1_ok, secret("m/3")).err(),
        Some(LinkError::MissingIdentity)
    );

    // Initiator pins real_r, but responder sends wrong_r's proof -> PeerMismatch BEFORE Msg 3.
    let (i_hs, msg1) = InitiatorHandshake::start(
        LinkAuthConfig::anonymous(Some(real_r.public_key())),
        secret("p/1"),
    )
    .unwrap();
    let (_, msg2_wrong) = ResponderHandshake::accept(
        LinkAuthConfig::public_relay(&wrong_r, None),
        &msg1,
        secret("p/2"),
    )
    .unwrap();
    assert_eq!(
        i_hs.finish(&msg2_wrong).err(),
        Some(LinkError::PeerMismatch)
    );

    // Initiator pins real_r, but responder is anonymous -> PeerMismatch BEFORE Msg 3.
    let (i_hs, msg1) = InitiatorHandshake::start(
        LinkAuthConfig::anonymous(Some(real_r.public_key())),
        secret("p/3"),
    )
    .unwrap();
    let (_, msg2_anon) =
        ResponderHandshake::accept(LinkAuthConfig::anonymous(None), &msg1, secret("p/4")).unwrap();
    assert_eq!(i_hs.finish(&msg2_anon).err(), Some(LinkError::PeerMismatch));

    // Initiator succeeds with matching expected_peer; responder pinning wrong initiator fails at finish.
    let (i_hs, msg1) = InitiatorHandshake::start(
        LinkAuthConfig::public_relay(&real_i, Some(real_r.public_key())),
        secret("p/5"),
    )
    .unwrap();
    let (r_hs, msg2) = ResponderHandshake::accept(
        LinkAuthConfig::public_relay(&real_r, Some(wrong_r.public_key())),
        &msg1,
        secret("p/6"),
    )
    .unwrap();
    let (_, msg3, peer) = i_hs.finish(&msg2).unwrap();
    assert_eq!(peer, Some(real_r.public_key()));
    assert_eq!(r_hs.finish(&msg3).err(), Some(LinkError::PeerMismatch));
}

#[test]
fn single_byte_tampering_across_all_handshake_and_record_positions() {
    let i_id = id_from_tag("link/tamper/i");
    let r_id = id_from_tag("link/tamper/r");

    for (i_rel, r_rel) in [(false, false), (true, true)] {
        let i_cfg = config_for(Some(&i_id), i_rel, None);
        let r_cfg = config_for(Some(&r_id), r_rel, None);
        let (i_hs, msg1) = InitiatorHandshake::start(i_cfg, secret("t/i")).unwrap();
        let (r_hs, msg2) = ResponderHandshake::accept(r_cfg, &msg1, secret("t/r")).unwrap();
        let (mut i_sess, msg3, _) = i_hs.finish(&msg2).unwrap();
        let (mut r_sess, _) = r_hs.finish(&msg3).unwrap();

        // Every byte of Msg 1 triggers Responder rejection or AEAD failure at Initiator.
        for pos in 0..MSG1_BYTES {
            let mut bad_m1 = msg1;
            bad_m1[pos] ^= 0x01;
            match ResponderHandshake::accept(r_cfg, &bad_m1, secret("t/r2")) {
                Err(_) => {}
                Ok((_r_bad, bad_m2)) => {
                    let (i_fresh, _) = InitiatorHandshake::start(i_cfg, secret("t/i")).unwrap();
                    assert!(
                        i_fresh.finish(&bad_m2).is_err(),
                        "msg1 tamper at byte {pos} (i_rel={i_rel}, r_rel={r_rel}) survived"
                    );
                }
            }
        }

        // Every byte of Msg 2 rejected at Initiator::finish.
        for pos in 0..MSG2_BYTES {
            let mut bad_m2 = msg2;
            bad_m2[pos] ^= 0x01;
            let (i_fresh, _) = InitiatorHandshake::start(i_cfg, secret("t/i")).unwrap();
            assert!(
                i_fresh.finish(&bad_m2).is_err(),
                "msg2 tamper at byte {pos} (i_rel={i_rel}, r_rel={r_rel}) succeeded"
            );
        }

        // Every byte of Msg 3 rejected at Responder::finish.
        for pos in 0..MSG3_BYTES {
            let mut bad_m3 = msg3;
            bad_m3[pos] ^= 0x01;
            let (_i_dummy, m1) = InitiatorHandshake::start(i_cfg, secret("t/i")).unwrap();
            let (r_fresh, _) = ResponderHandshake::accept(r_cfg, &m1, secret("t/r")).unwrap();
            assert!(
                r_fresh.finish(&bad_m3).is_err(),
                "msg3 tamper at byte {pos} (i_rel={i_rel}, r_rel={r_rel}) succeeded"
            );
        }

        // Every byte of a transport wire record (2B ct_len header + ciphertext + tag).
        let wire = i_sess
            .seal_data(b"integrity-check-payload")
            .unwrap()
            .pop()
            .unwrap();
        for pos in 0..wire.len() {
            let mut bad_wire = wire.clone();
            bad_wire[pos] ^= 0x01;
            let (mut r_clone_i, mut r_clone_r, _, _) =
                handshake_pair(i_cfg, r_cfg, secret("t/ri"), secret("t/rr"));
            let legit = r_clone_i
                .seal_data(b"integrity-check-payload")
                .unwrap()
                .pop()
                .unwrap();
            let mut mut_legit = legit.clone();
            mut_legit[pos] ^= 0x01;
            assert!(
                r_clone_r.open_wire_record(&mut_legit).is_err(),
                "wire record tamper at byte {pos} succeeded"
            );
            assert!(r_clone_r.is_aborted());
            assert_eq!(r_clone_r.recv_key_for_test(), ZERO32);
            assert_eq!(r_clone_r.send_key_for_test(), ZERO32);
        }
        assert_eq!(
            r_sess.open_wire_record(&wire).unwrap(),
            LinkEvent::Data(b"integrity-check-payload".to_vec())
        );
    }
}

#[test]
fn rejects_invalid_keys_flags_padding_and_domains() {
    let i_id = id_from_tag("link/bad/i");
    let r_id = id_from_tag("link/bad/r");

    // Zero ephemeral secret rejected on both start and accept.
    assert_eq!(
        InitiatorHandshake::start(LinkAuthConfig::anonymous(None), ZERO32).err(),
        Some(LinkError::InvalidKey)
    );
    let (_, valid_msg1) =
        InitiatorHandshake::start(LinkAuthConfig::anonymous(None), secret("bad/valid")).unwrap();
    assert_eq!(
        ResponderHandshake::accept(LinkAuthConfig::anonymous(None), &valid_msg1, ZERO32).err(),
        Some(LinkError::InvalidKey)
    );

    // Non-zero flags in Msg 1 rejected.
    let mut bad_flags = valid_msg1;
    bad_flags[1] = 0x01;
    assert_eq!(
        ResponderHandshake::accept(LinkAuthConfig::anonymous(None), &bad_flags, secret("bad/f"))
            .err(),
        Some(LinkError::UnsupportedFlags(0x01))
    );

    // Low-order X25519 points in Msg 1 and Msg 2 rejected.
    let low_order_x25519: Vec<[u8; 32]> = vec![
        ZERO32,
        {
            let mut k = [0_u8; 32];
            k[0] = 1;
            k
        },
        decode_hex_array("e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800"),
        decode_hex_array("5f9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f1157"),
        decode_hex_array("ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f"),
        decode_hex_array("edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f"),
        decode_hex_array("eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f"),
    ];
    for low in &low_order_x25519 {
        let mut bad_m1 = valid_msg1;
        bad_m1[2..34].copy_from_slice(low);
        assert_eq!(
            ResponderHandshake::accept(LinkAuthConfig::anonymous(None), &bad_m1, secret("bad/l1"))
                .err(),
            Some(LinkError::InvalidKey)
        );

        let (i_hs, m1) =
            InitiatorHandshake::start(LinkAuthConfig::anonymous(None), secret("bad/l2")).unwrap();
        let (_, mut bad_m2) =
            ResponderHandshake::accept(LinkAuthConfig::anonymous(None), &m1, secret("bad/l3"))
                .unwrap();
        bad_m2[1..33].copy_from_slice(low);
        assert_eq!(i_hs.finish(&bad_m2).err(), Some(LinkError::InvalidKey));
    }

    // Crafted valid-AEAD Msg 2 payloads exercising inner verify_auth_payload strictness.
    let craft_msg2 = |sk_i: [u8; 32], sk_r: [u8; 32], auth_r: [u8; AUTH_PT_BYTES]| {
        let (i_hs, msg1) =
            InitiatorHandshake::start(LinkAuthConfig::anonymous(None), sk_i).unwrap();
        let e_r = x25519_public(&sk_r).unwrap();
        let dh = x25519_dh(&sk_r, &msg1[2..34].try_into().unwrap()).unwrap();
        let h1 = sha256_h1(&msg1, &e_r);
        let (k_hs_r, n_hs_r) = split_hkdf_56(&h1, &dh, HS_R_INFO).unwrap();
        let enc_auth_r = aead_encrypt(&k_hs_r, &n_hs_r, &h1, &auth_r).unwrap();
        let mut msg2 = [0_u8; MSG2_BYTES];
        msg2[0] = LINK_VERSION;
        msg2[1..33].copy_from_slice(&e_r);
        msg2[33..178].copy_from_slice(&enc_auth_r);
        i_hs.finish(&msg2)
    };

    // Unknown mode byte 0x02 inside valid AEAD.
    let mut auth_bad_mode = [0_u8; AUTH_PT_BYTES];
    auth_bad_mode[0] = 0x02;
    assert_eq!(
        craft_msg2(secret("c/i1"), secret("c/r1"), auth_bad_mode).err(),
        Some(LinkError::AuthFailed)
    );

    // Non-zero anonymous padding (first and last byte).
    let mut auth_pad_first = [0_u8; AUTH_PT_BYTES];
    auth_pad_first[1] = 1;
    assert_eq!(
        craft_msg2(secret("c/i2"), secret("c/r2"), auth_pad_first).err(),
        Some(LinkError::AuthFailed)
    );
    let mut auth_pad_last = [0_u8; AUTH_PT_BYTES];
    auth_pad_last[128] = 1;
    assert_eq!(
        craft_msg2(secret("c/i3"), secret("c/r3"), auth_pad_last).err(),
        Some(LinkError::AuthFailed)
    );

    // Mode 0x01 with all-zero enc half -> InvalidKey.
    let mut auth_zero_enc = [0_u8; AUTH_PT_BYTES];
    auth_zero_enc[0] = AUTH_MODE_PUBLIC;
    auth_zero_enc[1..65].copy_from_slice(&r_id.public_key().to_bytes());
    auth_zero_enc[1..33].fill(0);
    assert_eq!(
        craft_msg2(secret("c/i4"), secret("c/r4"), auth_zero_enc).err(),
        Some(LinkError::InvalidKey)
    );

    // Mode 0x01 with small-order / non-canonical Ed25519 sign halves -> InvalidKey.
    let bad_ed25519_points: [[u8; 32]; 4] = [
        [
            1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0,
        ],
        decode_hex_array("ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f"),
        decode_hex_array("edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f"),
        [0xff; 32],
    ];
    for bad_sign in bad_ed25519_points {
        let mut auth_bad_ed = [0_u8; AUTH_PT_BYTES];
        auth_bad_ed[0] = AUTH_MODE_PUBLIC;
        auth_bad_ed[1..65].copy_from_slice(&r_id.public_key().to_bytes());
        auth_bad_ed[33..65].copy_from_slice(&bad_sign);
        assert_eq!(
            craft_msg2(secret("c/i5"), secret("c/r5"), auth_bad_ed).err(),
            Some(LinkError::InvalidKey)
        );
    }

    // Wrong signature domain (AUTH_I_DOMAIN used in Msg 2 instead of AUTH_R_DOMAIN).
    let sk_i = secret("c/i6");
    let sk_r = secret("c/r6");
    let (_, msg1) = InitiatorHandshake::start(LinkAuthConfig::anonymous(None), sk_i).unwrap();
    let e_r = x25519_public(&sk_r).unwrap();
    let h1 = sha256_h1(&msg1, &e_r);
    let mut domain_msg = [0_u8; 96];
    domain_msg[..32].copy_from_slice(&h1);
    domain_msg[32..].copy_from_slice(&r_id.public_key().to_bytes());
    let wrong_domain_sig = r_id.sign(AUTH_I_DOMAIN, &domain_msg).unwrap();
    let mut auth_wrong_domain = [0_u8; AUTH_PT_BYTES];
    auth_wrong_domain[0] = AUTH_MODE_PUBLIC;
    auth_wrong_domain[1..65].copy_from_slice(&r_id.public_key().to_bytes());
    auth_wrong_domain[65..129].copy_from_slice(&wrong_domain_sig);
    assert_eq!(
        craft_msg2(sk_i, sk_r, auth_wrong_domain).err(),
        Some(LinkError::AuthFailed)
    );

    // Mismatched signer key (signed by i_id while claiming r_id's public key).
    let mismatched_sig = i_id.sign(AUTH_R_DOMAIN, &domain_msg).unwrap();
    let mut auth_wrong_signer = [0_u8; AUTH_PT_BYTES];
    auth_wrong_signer[0] = AUTH_MODE_PUBLIC;
    auth_wrong_signer[1..65].copy_from_slice(&r_id.public_key().to_bytes());
    auth_wrong_signer[65..129].copy_from_slice(&mismatched_sig);
    assert_eq!(
        craft_msg2(sk_i, sk_r, auth_wrong_signer).err(),
        Some(LinkError::AuthFailed)
    );

    // Crafted valid-AEAD Msg 3 with wrong domain / padding fails ResponderHandshake::finish.
    let (i_hs, m1) =
        InitiatorHandshake::start(LinkAuthConfig::public_relay(&i_id, None), secret("c/i7"))
            .unwrap();
    let e_i = x25519_public(&secret("c/i7")).unwrap();
    let (r_hs, m2) =
        ResponderHandshake::accept(LinkAuthConfig::anonymous(None), &m1, secret("c/r7")).unwrap();
    let dh = x25519_dh(&secret("c/r7"), &e_i).unwrap();
    let e_r: [u8; 32] = m2[1..33].try_into().unwrap();
    let h1_3 = sha256_h1(&m1, &e_r);
    let h2_3 = sha256_transcript(H2_DOMAIN, &h1_3, &m2[33..178]);
    let (k_hs_i, n_hs_i) = split_hkdf_56(&h2_3, &dh, HS_I_INFO).unwrap();
    let mut msg_3_body = [0_u8; 96];
    msg_3_body[..32].copy_from_slice(&h2_3);
    msg_3_body[32..].copy_from_slice(&i_id.public_key().to_bytes());
    let wrong_sig_3 = i_id.sign(AUTH_R_DOMAIN, &msg_3_body).unwrap();
    let mut bad_auth_3 = [0_u8; AUTH_PT_BYTES];
    bad_auth_3[0] = AUTH_MODE_PUBLIC;
    bad_auth_3[1..65].copy_from_slice(&i_id.public_key().to_bytes());
    bad_auth_3[65..129].copy_from_slice(&wrong_sig_3);
    let bad_msg3: [u8; MSG3_BYTES] = aead_encrypt(&k_hs_i, &n_hs_i, &h2_3, &bad_auth_3)
        .unwrap()
        .try_into()
        .unwrap();
    drop(i_hs);
    assert_eq!(r_hs.finish(&bad_msg3).err(), Some(LinkError::AuthFailed));
}

#[test]
fn downgrade_byte_zero_legacy_disambiguation() {
    assert_eq!(
        check_msg1_prefix(0x00).err(),
        Some(LinkError::UnsupportedVersion(0x00))
    );
    assert!(check_msg1_prefix(LINK_VERSION).is_ok());
    assert_eq!(
        check_msg1_prefix(0x02).err(),
        Some(LinkError::UnsupportedVersion(0x02))
    );

    // Legacy 4-byte length header in 1..=32_768 always starts with 0x00.
    let (_, mut msg1) =
        InitiatorHandshake::start(LinkAuthConfig::anonymous(None), secret("dg/1")).unwrap();
    msg1[0] = 0x00;
    assert_eq!(
        ResponderHandshake::accept(LinkAuthConfig::anonymous(None), &msg1, secret("dg/2")).err(),
        Some(LinkError::UnsupportedVersion(0x00))
    );
}

#[test]
fn record_bounds_ordering_reflection_and_malformed_inner_records() {
    // validate_record_len exact boundary checks.
    assert_eq!(
        validate_record_len(0_u16.to_be_bytes()).err(),
        Some(LinkError::InvalidRecordLength(0))
    );
    assert_eq!(
        validate_record_len(16_u16.to_be_bytes()).err(),
        Some(LinkError::InvalidRecordLength(16))
    );
    assert_eq!(validate_record_len(17_u16.to_be_bytes()), Ok(17));
    assert_eq!(
        validate_record_len((MAX_RECORD_CT_BYTES as u16).to_be_bytes()),
        Ok(MAX_RECORD_CT_BYTES)
    );
    assert_eq!(
        validate_record_len(((MAX_RECORD_CT_BYTES + 1) as u16).to_be_bytes()).err(),
        Some(LinkError::InvalidRecordLength(MAX_RECORD_CT_BYTES + 1))
    );
    assert_eq!(
        validate_record_len(u16::MAX.to_be_bytes()).err(),
        Some(LinkError::InvalidRecordLength(u16::MAX as usize))
    );

    let (mut i_sess, mut r_sess, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("rec/i"),
        secret("rec/r"),
    );

    // Invalid outgoing payload lengths do NOT poison the session.
    assert_eq!(
        i_sess.seal_data(&[]).err(),
        Some(LinkError::InvalidPayloadLength(0))
    );
    assert_eq!(
        i_sess.seal_data(&vec![0xab; MAX_DATA_BYTES + 1]).err(),
        Some(LinkError::InvalidPayloadLength(MAX_DATA_BYTES + 1))
    );
    assert!(!i_sess.is_aborted());

    // Exact 1-byte and 32,768-byte DATA boundaries round-trip.
    let one = i_sess.seal_data(&[0x42]).unwrap().pop().unwrap();
    assert_eq!(one.len(), 20); // 2 + 1 + 1 + 16
    assert_eq!(
        r_sess.open_wire_record(&one).unwrap(),
        LinkEvent::Data(vec![0x42])
    );

    let max_pt = vec![0x5a; MAX_DATA_BYTES];
    let max_wire = i_sess.seal_data(&max_pt).unwrap().pop().unwrap();
    assert_eq!(max_wire.len(), MAX_RECORD_WIRE_BYTES);
    assert_eq!(
        r_sess.open_wire_record(&max_wire).unwrap(),
        LinkEvent::Data(max_pt)
    );

    // Replay of already-opened record aborts receiver session.
    assert_eq!(
        r_sess.open_wire_record(&one).err(),
        Some(LinkError::AuthFailed)
    );
    assert!(r_sess.is_aborted());
    assert_eq!(r_sess.send_key_for_test(), ZERO32);
    assert_eq!(r_sess.recv_key_for_test(), ZERO32);
    assert_eq!(
        r_sess.seal_data(b"after-abort").err(),
        Some(LinkError::Aborted)
    );

    // Reflected own record, out-of-order, and truncated wire record all fail and abort.
    let (mut i2, mut r2, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("rec/i2"),
        secret("rec/r2"),
    );
    let m_a = i2.seal_data(b"a").unwrap().pop().unwrap();
    let m_b = i2.seal_data(b"b").unwrap().pop().unwrap();
    assert_eq!(i2.open_wire_record(&m_a).err(), Some(LinkError::AuthFailed));
    assert!(i2.is_aborted());
    assert_eq!(r2.open_wire_record(&m_b).err(), Some(LinkError::AuthFailed));
    assert!(r2.is_aborted());

    let (mut i3, mut r3, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("rec/i3"),
        secret("rec/r3"),
    );
    let m_c = i3.seal_data(b"truncate-me").unwrap().pop().unwrap();
    assert!(r3.open_wire_record(&m_c[..m_c.len() - 1]).is_err());
    assert!(r3.is_aborted());

    // Crafted valid-AEAD malformed inner records fail cleanly and zeroize keys.
    let bad_inners: [Vec<u8>; 6] = [
        vec![],
        vec![0x00],
        vec![0x04, 0x01],
        vec![RECORD_DATA],
        vec![RECORD_REKEY, 0x00],
        vec![RECORD_CLOSE, 0x00],
    ];
    for (idx, bad_pt) in bad_inners.into_iter().enumerate() {
        let (i4, mut r4, _, _) = handshake_pair(
            LinkAuthConfig::anonymous(None),
            LinkAuthConfig::anonymous(None),
            secret(&format!("rec/mi/{idx}")),
            secret(&format!("rec/mr/{idx}")),
        );
        let send_key = i4.send_key_for_test();
        let ct_len = (bad_pt.len() + AEAD_TAG_BYTES) as u16;
        let aad = ct_len.to_be_bytes();
        let nonce = [0_u8; AEAD_NONCE_BYTES]; // dir=0, epoch=0, counter=0
        let ct = aead_encrypt(&send_key, &nonce, &aad, &bad_pt).unwrap();
        let res = r4.open_record(&ct);
        assert!(res.is_err(), "accepted malformed inner plaintext #{idx}");
        assert!(r4.is_aborted());
        assert_eq!(r4.send_key_for_test(), ZERO32);
        assert_eq!(r4.recv_key_for_test(), ZERO32);
    }
}

#[test]
fn rekey_thresholds_anti_spam_and_overflow_guards() {
    // 1. Small threshold: record-count trigger and byte-count trigger across multiple epochs.
    let (mut i_sess, mut r_sess, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("rk/i1"),
        secret("rk/r1"),
    );
    i_sess.set_rekey_thresholds_for_test(3, 100);

    for n in 0..7_u8 {
        let payload = vec![n; 40]; // 3rd record hits byte threshold (3*40=120 >= 100), or 3 records.
        let batch = i_sess.seal_data(&payload).unwrap();
        let event = r_sess.open_wire_record(&batch[0]).unwrap();
        assert_eq!(event, LinkEvent::Data(payload));
        if batch.len() == 2 {
            assert_eq!(
                r_sess.open_wire_record(&batch[1]).unwrap(),
                LinkEvent::Rekeyed
            );
        }
        assert_eq!(i_sess.send_key_for_test(), r_sess.recv_key_for_test());
        assert_eq!(i_sess.send_epoch(), r_sess.recv_epoch());
    }
    assert!(i_sess.send_epoch() >= 2);

    // Independent R -> I byte threshold trigger.
    r_sess.set_rekey_thresholds_for_test(1000, 50);
    let r_batch1 = r_sess.seal_data(&[0x11; 30]).unwrap();
    assert_eq!(r_batch1.len(), 1);
    assert_eq!(r_sess.send_epoch(), 0);
    let r_batch2 = r_sess.seal_data(&[0x22; 20]).unwrap();
    assert_eq!(r_batch2.len(), 2);
    assert_eq!(r_sess.send_epoch(), 1);
    assert_eq!(
        i_sess.open_wire_record(&r_batch1[0]).unwrap(),
        LinkEvent::Data(vec![0x11; 30])
    );
    assert_eq!(
        i_sess.open_wire_record(&r_batch2[0]).unwrap(),
        LinkEvent::Data(vec![0x22; 20])
    );
    assert_eq!(
        i_sess.open_wire_record(&r_batch2[1]).unwrap(),
        LinkEvent::Rekeyed
    );
    assert_eq!(i_sess.recv_epoch(), 1);

    // 2. Exact production threshold boundaries (without encrypting 65,536 records).
    let (mut i_rec_bound, mut r_rec_bound, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("rk/bi"),
        secret("rk/br"),
    );
    i_rec_bound.set_send_counters_for_test(0, REKEY_AFTER_RECORDS - 2, REKEY_AFTER_RECORDS - 2, 0);
    r_rec_bound.set_recv_counters_for_test(0, REKEY_AFTER_RECORDS - 2, REKEY_AFTER_RECORDS - 2);
    let b1 = i_rec_bound.seal_data(b"a").unwrap();
    assert_eq!(b1.len(), 1);
    assert_eq!(i_rec_bound.send_epoch(), 0);
    let b2 = i_rec_bound.seal_data(b"b").unwrap();
    assert_eq!(b2.len(), 2);
    assert_eq!(i_rec_bound.send_epoch(), 1);
    assert_eq!(
        r_rec_bound.open_wire_record(&b1[0]).unwrap(),
        LinkEvent::Data(b"a".to_vec())
    );
    assert_eq!(
        r_rec_bound.open_wire_record(&b2[0]).unwrap(),
        LinkEvent::Data(b"b".to_vec())
    );
    assert_eq!(
        r_rec_bound.open_wire_record(&b2[1]).unwrap(),
        LinkEvent::Rekeyed
    );
    assert_eq!(r_rec_bound.recv_epoch(), 1);

    let (mut i_byte_bound, mut r_byte_bound, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("rk/byi"),
        secret("rk/byr"),
    );
    i_byte_bound.set_send_counters_for_test(0, 10, 10, REKEY_AFTER_BYTES - 10);
    r_byte_bound.set_recv_counters_for_test(0, 10, 10);
    let bb1 = i_byte_bound.seal_data(&[1; 9]).unwrap();
    assert_eq!(bb1.len(), 1);
    let bb2 = i_byte_bound.seal_data(&[2; 1]).unwrap();
    assert_eq!(bb2.len(), 2);
    assert_eq!(i_byte_bound.send_epoch(), 1);
    assert_eq!(
        r_byte_bound.open_wire_record(&bb1[0]).unwrap(),
        LinkEvent::Data(vec![1; 9])
    );
    assert_eq!(
        r_byte_bound.open_wire_record(&bb2[0]).unwrap(),
        LinkEvent::Data(vec![2; 1])
    );
    assert_eq!(
        r_byte_bound.open_wire_record(&bb2[1]).unwrap(),
        LinkEvent::Rekeyed
    );

    // 3. Anti-spam: initial REKEY with 0 DATA and consecutive REKEYs with 0 DATA rejected.
    let (i_spam, mut r_spam, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("rk/si"),
        secret("rk/sr"),
    );
    let key0 = i_spam.send_key_for_test();
    let rekey0 = aead_encrypt(
        &key0,
        &[0_u8; AEAD_NONCE_BYTES],
        &17_u16.to_be_bytes(),
        &[RECORD_REKEY],
    )
    .unwrap();
    assert_eq!(
        r_spam.open_record(&rekey0).err(),
        Some(LinkError::UnexpectedRekey)
    );
    assert!(r_spam.is_aborted());

    let (mut i_spam2, mut r_spam2, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("rk/si2"),
        secret("rk/sr2"),
    );
    i_spam2.set_rekey_thresholds_for_test(1, REKEY_AFTER_BYTES);
    let legit = i_spam2.seal_data(b"one").unwrap();
    assert_eq!(legit.len(), 2);
    assert_eq!(
        r_spam2.open_wire_record(&legit[0]).unwrap(),
        LinkEvent::Data(b"one".to_vec())
    );
    assert_eq!(
        r_spam2.open_wire_record(&legit[1]).unwrap(),
        LinkEvent::Rekeyed
    );
    let key1 = i_spam2.send_key_for_test();
    let mut nonce1 = [0_u8; AEAD_NONCE_BYTES];
    nonce1[8..16].copy_from_slice(&1_u64.to_be_bytes());
    let extra_rekey = aead_encrypt(&key1, &nonce1, &17_u16.to_be_bytes(), &[RECORD_REKEY]).unwrap();
    assert_eq!(
        r_spam2.open_record(&extra_rekey).err(),
        Some(LinkError::UnexpectedRekey)
    );
    assert!(r_spam2.is_aborted());

    // 4. Overflow guards on counter and epoch.
    let (mut i_ovf, _, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("rk/oi"),
        secret("rk/or"),
    );
    i_ovf.set_send_counters_for_test(0, u64::MAX - 2, 0, 0);
    assert_eq!(i_ovf.seal_data(b"last").unwrap().len(), 1);
    assert_eq!(
        i_ovf.seal_data(b"too-far").err(),
        Some(LinkError::CounterOverflow)
    );
    assert!(i_ovf.is_aborted());

    let (mut i_close_last, mut r_close_last, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("rk/ci"),
        secret("rk/cr"),
    );
    i_close_last.set_send_counters_for_test(0, u64::MAX - 1, 0, 0);
    r_close_last.set_recv_counters_for_test(0, u64::MAX - 1, 0);
    let close_ok = i_close_last.seal_close().unwrap();
    assert_eq!(
        r_close_last.open_wire_record(&close_ok).unwrap(),
        LinkEvent::Closed
    );

    let (mut i_ep_max, _, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("rk/ei"),
        secret("rk/er"),
    );
    i_ep_max.set_send_counters_for_test(u64::MAX, 0, 0, 0);
    assert_eq!(
        i_ep_max.seal_data(b"x").err(),
        Some(LinkError::CounterOverflow)
    );
    assert!(i_ep_max.is_aborted());

    let (mut i_r_max, mut r_r_max, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("rk/rei"),
        secret("rk/rer"),
    );
    i_r_max.set_rekey_thresholds_for_test(1, REKEY_AFTER_BYTES);
    i_r_max.set_send_counters_for_test(u64::MAX - 1, 0, 0, 0);
    // Receiver already at u64::MAX refuses epoch wrap on REKEY.
    let mut dir = DirectionState::new(DIR_I2R, Zeroizing::new(i_r_max.send_key_for_test()));
    dir.epoch = u64::MAX;
    let rekey_ovf = dir.seal_record(RECORD_REKEY, &[]).unwrap();
    r_r_max.set_recv_counters_for_test(u64::MAX, 0, 1);
    assert_eq!(
        r_r_max.open_wire_record(&rekey_ovf).err(),
        Some(LinkError::CounterOverflow)
    );
    assert!(r_r_max.is_aborted());
}

#[test]
fn close_simultaneous_close_and_zeroization_checks() {
    let i_id = id_from_tag("link/close/i");
    let r_id = id_from_tag("link/close/r");

    // 1. Clean CLOSE zeroizes keys and blocks further reads/writes.
    let (mut i_sess, mut r_sess, _, _) = handshake_pair(
        LinkAuthConfig::public_relay(&i_id, None),
        LinkAuthConfig::public_relay(&r_id, None),
        secret("cl/i1"),
        secret("cl/r1"),
    );
    let close_wire = i_sess.seal_close().unwrap();
    assert!(i_sess.is_send_closed());
    assert_eq!(i_sess.send_key_for_test(), ZERO32);
    assert_eq!(i_sess.seal_data(b"x").err(), Some(LinkError::Closed));
    assert_eq!(i_sess.seal_close().err(), Some(LinkError::Closed));

    assert_eq!(
        r_sess.open_wire_record(&close_wire).unwrap(),
        LinkEvent::Closed
    );
    assert!(r_sess.is_peer_closed());
    assert!(r_sess.is_send_closed());
    assert_eq!(r_sess.send_key_for_test(), ZERO32);
    assert_eq!(r_sess.recv_key_for_test(), ZERO32);
    assert_eq!(
        r_sess.open_wire_record(&close_wire).err(),
        Some(LinkError::Closed)
    );
    assert_eq!(r_sess.seal_close().err(), Some(LinkError::Closed));

    // 2. Simultaneous CLOSE works cleanly in both directions.
    let (mut i_sim, mut r_sim, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("cl/i2"),
        secret("cl/r2"),
    );
    let c_i = i_sim.seal_close().unwrap();
    let c_r = r_sim.seal_close().unwrap();
    assert_eq!(r_sim.open_wire_record(&c_i).unwrap(), LinkEvent::Closed);
    assert_eq!(i_sim.open_wire_record(&c_r).unwrap(), LinkEvent::Closed);
    assert_eq!(i_sim.recv_key_for_test(), ZERO32);
    assert_eq!(r_sim.recv_key_for_test(), ZERO32);

    // 3. Explicit abort zeroizes both keys.
    let (mut i_ab, _, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("cl/i3"),
        secret("cl/r3"),
    );
    assert_ne!(i_ab.send_key_for_test(), ZERO32);
    assert_ne!(i_ab.recv_key_for_test(), ZERO32);
    i_ab.abort();
    assert!(i_ab.is_aborted());
    assert_eq!(i_ab.send_key_for_test(), ZERO32);
    assert_eq!(i_ab.recv_key_for_test(), ZERO32);

    // 4. Debug output never leaks secret keys.
    let sk_i = secret("dbg/i");
    let sk_r = secret("dbg/r");
    let cfg = LinkAuthConfig::public_relay(&i_id, Some(r_id.public_key()));
    let (i_hs, m1) = InitiatorHandshake::start(cfg, sk_i).unwrap();
    let (r_hs, m2) =
        ResponderHandshake::accept(LinkAuthConfig::public_relay(&r_id, None), &m1, sk_r).unwrap();
    assert!(!format!("{cfg:?}").contains(&hex::encode(i_id.seed_bytes())));
    assert!(!format!("{i_hs:?}").contains(&hex::encode(sk_i)));
    assert!(!format!("{r_hs:?}").contains(&hex::encode(sk_r)));
    let (sess, _, _) = i_hs.finish(&m2).unwrap();
    let dbg = format!("{sess:?}");
    assert!(!dbg.contains(&hex::encode(sess.send_key_for_test())));
    assert!(!dbg.contains(&hex::encode(sess.recv_key_for_test())));
}

/// The link binding names one connection: both ends compute the same value, and a second
/// handshake (even with the same identities) gives a different one (E-7 part 2c, D-31).
#[test]
fn both_ends_share_one_link_binding_and_two_handshakes_differ() {
    let (i_one, r_one, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("bind/i1"),
        secret("bind/r1"),
    );
    assert!(i_one.binding() == r_one.binding());
    let (i_two, r_two, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("bind/i2"),
        secret("bind/r2"),
    );
    assert!(i_two.binding() == r_two.binding());
    assert!(i_one.binding() != i_two.binding());
    // One changed ephemeral key on one side is enough to change it.
    let (i_three, r_three, _, _) = handshake_pair(
        LinkAuthConfig::anonymous(None),
        LinkAuthConfig::anonymous(None),
        secret("bind/i1"),
        secret("bind/r3"),
    );
    assert!(i_three.binding() == r_three.binding());
    assert!(i_three.binding() != i_one.binding());
}
