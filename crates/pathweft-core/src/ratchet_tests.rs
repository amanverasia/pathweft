use super::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

// ---- helpers ------------------------------------------------------------------------------------

fn h32(label: &str) -> [u8; 32] {
    Sha256::digest(label.as_bytes()).into()
}

/// Source of caller-supplied fresh DH secrets: unique per call, deterministic per test.
struct Fresh(u64, String);

impl Fresh {
    fn new(tag: &str) -> Fresh {
        Fresh(0, tag.to_string())
    }
    fn next(&mut self) -> [u8; 32] {
        self.0 += 1;
        h32(&format!("test/fresh/{}/{}", self.1, self.0))
    }
}

struct World {
    ik_a: [u8; 32],
    ek_a: [u8; 32],
    ik_b: [u8; 32],
    hk_b: [u8; 32],
    ad: [u8; AD_BYTES],
    hello: bool,
}

impl World {
    fn new(tag: &str, hello: bool) -> World {
        let mut ad = [0_u8; AD_BYTES];
        for (i, chunk) in ad.chunks_mut(32).enumerate() {
            chunk.copy_from_slice(&h32(&format!("test/ad/{tag}/{i}")));
        }
        World {
            ik_a: h32(&format!("test/{tag}/ik_a")),
            ek_a: h32(&format!("test/{tag}/ek_a")),
            ik_b: h32(&format!("test/{tag}/ik_b")),
            hk_b: h32(&format!("test/{tag}/hk_b")),
            ad,
            hello,
        }
    }

    fn alice(&self) -> Session {
        let ik_b_pub = x25519_public_key(&self.ik_b);
        let hk_b_pub = x25519_public_key(&self.hk_b);
        let sk = derive_sk_initiator(
            &self.ik_a,
            &self.ek_a,
            &ik_b_pub,
            self.hello.then_some(hk_b_pub),
        )
        .unwrap();
        Session::init_alice(
            &sk,
            self.ad,
            if self.hello { hk_b_pub } else { ik_b_pub },
            h32("test/alice/dh"),
            Some(Init {
                ek_pub: x25519_public_key(&self.ek_a),
                hello_id: self.hello.then_some(7),
            }),
        )
        .unwrap()
    }

    fn bob(&self, first: &Header) -> Session {
        let init = first.init.expect("first flight carries init");
        let sk = derive_sk_responder(
            &self.ik_b,
            &x25519_public_key(&self.ik_a),
            &init.ek_pub,
            self.hello.then_some(self.hk_b),
        )
        .unwrap();
        Session::init_bob(&sk, self.ad, if self.hello { self.hk_b } else { self.ik_b }).unwrap()
    }
}

fn send(s: &mut Session, plaintext: &[u8]) -> (Header, Vec<u8>) {
    let (next, header, ciphertext) = s.encrypt(plaintext).unwrap();
    *s = next;
    (header, ciphertext)
}

fn recv(
    s: &mut Session,
    header: &Header,
    ciphertext: &[u8],
    fresh: &mut Fresh,
) -> Result<Vec<u8>, RatchetError> {
    let (next, plaintext) = s.decrypt(header, ciphertext, fresh.next())?;
    *s = next;
    Ok(plaintext.to_vec())
}

/// Decrypt that must fail and must leave the receiver byte-identical.
fn recv_fails(
    s: &Session,
    header: &Header,
    ciphertext: &[u8],
    fresh: &mut Fresh,
    expected: RatchetError,
) {
    let before = s.to_json();
    let result = s.decrypt(header, ciphertext, fresh.next());
    assert_eq!(result.err(), Some(expected));
    assert_eq!(*before, *s.to_json(), "state changed on a failed decrypt");
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn clear_hooks() {
    hook::ENCRYPTED.with(|k| k.borrow_mut().clear());
    hook::DECRYPTED.with(|k| k.borrow_mut().clear());
}

fn assert_keys_never_reused() {
    let enc = hook::ENCRYPTED.with(|k| k.borrow().clone());
    let dec = hook::DECRYPTED.with(|k| k.borrow().clone());
    let enc_set: std::collections::HashSet<_> = enc.iter().copied().collect();
    let dec_set: std::collections::HashSet<_> = dec.iter().copied().collect();
    assert_eq!(
        enc_set.len(),
        enc.len(),
        "a message key was used to encrypt twice"
    );
    assert_eq!(
        dec_set.len(),
        dec.len(),
        "a message key was used to decrypt twice"
    );
    assert!(
        dec_set.is_subset(&enc_set),
        "decrypted with a key nobody encrypted with"
    );
}

// ---- (a) conversation ----------------------------------------------------------------------------

#[test]
fn two_party_conversation_both_scenarios() {
    for hello in [true, false] {
        let w = World::new("conv", hello);
        let mut fresh = Fresh::new("conv");
        let mut a = w.alice();
        assert!(a.has_init() && !a.is_established());
        let (h0, c0) = send(&mut a, b"hello bob 0");
        let (h1, c1) = send(&mut a, b"hello bob 1");
        let init = h0.init.unwrap();
        assert_eq!(init.ek_pub, x25519_public_key(&w.ek_a));
        assert_eq!(init.hello_id, hello.then_some(7));
        assert_eq!(h1.init, h0.init);
        assert_eq!(h0.to_bytes().len(), if hello { 82 } else { 74 });
        let mut b = w.bob(&h0);
        assert!(!b.can_send() && !b.is_established());
        assert_eq!(b.encrypt(b"x").err(), Some(RatchetError::NoChain));
        assert_eq!(recv(&mut b, &h0, &c0, &mut fresh).unwrap(), b"hello bob 0");
        assert!(b.is_established() && !b.has_init());
        assert_eq!(recv(&mut b, &h1, &c1, &mut fresh).unwrap(), b"hello bob 1");
        for round in 0..12 {
            let reply = format!("reply {round}");
            let (h, c) = send(&mut b, reply.as_bytes());
            assert_eq!(h.init, None);
            assert_eq!(recv(&mut a, &h, &c, &mut fresh).unwrap(), reply.as_bytes());
            assert!(a.is_established() && !a.has_init());
            assert_eq!(a.remote_ratchet_public(), Some(b.ratchet_public()));
            let text = format!("alice {round}");
            let (h, c) = send(&mut a, text.as_bytes());
            assert_eq!(h.init, None);
            assert_eq!(recv(&mut b, &h, &c, &mut fresh).unwrap(), text.as_bytes());
        }
        assert_eq!(a.skipped_len(), 0);
        assert_eq!(b.skipped_len(), 0);
        assert!(a.pn() <= 1 && b.pn() <= 1);
    }
}

#[test]
fn sk_agrees_between_roles_and_depends_on_hello() {
    let w = World::new("sk", true);
    let ik_b_pub = x25519_public_key(&w.ik_b);
    let hk_b_pub = x25519_public_key(&w.hk_b);
    let ek_pub = x25519_public_key(&w.ek_a);
    let ik_a_pub = x25519_public_key(&w.ik_a);
    let with = derive_sk_initiator(&w.ik_a, &w.ek_a, &ik_b_pub, Some(hk_b_pub)).unwrap();
    let with_b = derive_sk_responder(&w.ik_b, &ik_a_pub, &ek_pub, Some(w.hk_b)).unwrap();
    assert_eq!(*with, *with_b);
    let without = derive_sk_initiator(&w.ik_a, &w.ek_a, &ik_b_pub, None).unwrap();
    let without_b = derive_sk_responder(&w.ik_b, &ik_a_pub, &ek_pub, None).unwrap();
    assert_eq!(*without, *without_b);
    assert_ne!(*with, *without);
    // Low-order peer keys are refused.
    assert_eq!(
        derive_sk_initiator(&w.ik_a, &w.ek_a, &[0; 32], None).err(),
        Some(RatchetError::Malformed)
    );
    assert_eq!(
        derive_sk_responder(&w.ik_b, &[0; 32], &ek_pub, None).err(),
        Some(RatchetError::Malformed)
    );
}

// ---- (b) loss, duplication, reordering, tampering ------------------------------------------------

/// Alice and Bob after a first exchange so both have sending chains; Alice has then sent `count`
/// further messages that are returned unsent to Bob.
fn established(hello: bool, tag: &str) -> (Session, Session, Fresh, World) {
    let w = World::new(tag, hello);
    let mut fresh = Fresh::new(tag);
    let mut a = w.alice();
    let (h, c) = send(&mut a, b"first");
    let mut b = w.bob(&h);
    recv(&mut b, &h, &c, &mut fresh).unwrap();
    let (h, c) = send(&mut b, b"first reply");
    recv(&mut a, &h, &c, &mut fresh).unwrap();
    (a, b, fresh, w)
}

#[test]
fn loss_duplication_and_reordering() {
    for hello in [true, false] {
        let (mut a, mut b, mut fresh, _) = established(hello, "reorder");
        let msgs: Vec<_> = (0..10)
            .map(|i| (i, send(&mut a, format!("m{i}").as_bytes())))
            .collect();
        // Deliver 9, 3, 0, 5; messages 1, 2, 4, 6, 7, 8 are delayed; 2 is lost for good.
        for i in [9, 3, 0, 5] {
            let (h, c) = &msgs[i].1;
            assert_eq!(
                recv(&mut b, h, c, &mut fresh).unwrap(),
                format!("m{i}").as_bytes()
            );
        }
        assert_eq!(b.skipped_len(), 6);
        // A duplicate fails with Auth and leaves the receiver unchanged.
        for i in [9, 3, 0, 5] {
            let (h, c) = &msgs[i].1;
            recv_fails(&b, h, c, &mut fresh, RatchetError::Auth);
        }
        for i in [7, 1, 8, 4, 6] {
            let (h, c) = &msgs[i].1;
            assert_eq!(
                recv(&mut b, h, c, &mut fresh).unwrap(),
                format!("m{i}").as_bytes()
            );
        }
        assert_eq!(b.skipped_len(), 1); // message 2 was never delivered
        let (h, c) = &msgs[1].1;
        recv_fails(&b, h, c, &mut fresh, RatchetError::Auth);
        // Message 2 is still decryptable later, then it is consumed.
        let (h, c) = &msgs[2].1;
        assert_eq!(recv(&mut b, h, c, &mut fresh).unwrap(), b"m2");
        assert_eq!(b.skipped_len(), 0);
        recv_fails(&b, h, c, &mut fresh, RatchetError::Auth);
    }
}

/// E-23: skipped keys carry the time the node stamped them; only stamped keys older than the
/// cutoff are dropped, and the time survives the JSON form (absent while unstamped).
#[test]
fn skipped_keys_are_stamped_and_dropped_by_age_and_the_time_round_trips() {
    let (mut a, mut b, mut fresh, _) = established(true, "age");
    let msgs: Vec<_> = (0..4)
        .map(|i| send(&mut a, format!("m{i}").as_bytes()))
        .collect();
    // Deliver 1: message 0 is skipped (its key stored, not stamped).
    recv(&mut b, &msgs[1].0, &msgs[1].1, &mut fresh).unwrap();
    assert_eq!(b.skipped_made_ms(), vec![0]);
    assert!(
        !b.to_json().contains("made_ms"),
        "an unstamped key writes no time"
    );
    assert_eq!(
        b.drop_skipped_made_before(u64::MAX),
        0,
        "unstamped keys are kept"
    );
    assert_eq!(b.stamp_skipped(1_000), 1);
    assert_eq!(b.stamp_skipped(5_000), 0, "a stamp is never moved");
    // Deliver 3: message 2 is skipped too, made later.
    recv(&mut b, &msgs[3].0, &msgs[3].1, &mut fresh).unwrap();
    assert_eq!(b.stamp_skipped(2_000), 1);
    assert_eq!(b.skipped_made_ms(), vec![1_000, 2_000]);
    // The times survive the stored form.
    let loaded = Session::from_json(&b.to_json()).unwrap();
    assert_eq!(loaded.skipped_made_ms(), vec![1_000, 2_000]);
    // A key made exactly at the cutoff stays; one made before it goes.
    assert_eq!(b.drop_skipped_made_before(1_000), 0);
    assert_eq!(b.drop_skipped_made_before(1_001), 1);
    assert_eq!(b.skipped_made_ms(), vec![2_000]);
    // Message 0's key is gone: it can no longer be read. Message 2 still can.
    recv_fails(&b, &msgs[0].0, &msgs[0].1, &mut fresh, RatchetError::Auth);
    assert_eq!(
        recv(&mut b, &msgs[2].0, &msgs[2].1, &mut fresh).unwrap(),
        b"m2"
    );
    assert_eq!(b.skipped_len(), 0);
}

#[test]
fn old_chain_messages_after_a_dh_step_and_loss_across_chains() {
    let (mut a, mut b, mut fresh, _) = established(true, "chains");
    let a1 = send(&mut a, b"a1");
    let a2 = send(&mut a, b"a2");
    let a3 = send(&mut a, b"a3");
    recv(&mut b, &a2.0, &a2.1, &mut fresh).unwrap(); // a1 skipped
    let b1 = send(&mut b, b"b1");
    recv(&mut a, &b1.0, &b1.1, &mut fresh).unwrap();
    let a4 = send(&mut a, b"a4"); // new chain, pn = 3
    assert_eq!(a4.0.pn, 3);
    recv(&mut b, &a4.0, &a4.1, &mut fresh).unwrap(); // skips a3 (and keeps a1)
    assert_eq!(b.skipped_len(), 2);
    assert_eq!(recv(&mut b, &a3.0, &a3.1, &mut fresh).unwrap(), b"a3");
    assert_eq!(recv(&mut b, &a1.0, &a1.1, &mut fresh).unwrap(), b"a1");
    assert_eq!(b.skipped_len(), 0);
}

#[test]
fn tampered_ciphertext_and_header_fail_with_auth_and_change_nothing() {
    for hello in [true, false] {
        // A message in the middle of an established chain, so only the associated data (not the
        // key derivation) can catch changes to pn and the init block.
        let (mut a, mut b, mut fresh, _) = established(hello, "tamper");
        let (h0, c0) = send(&mut a, b"zero");
        recv(&mut b, &h0, &c0, &mut fresh).unwrap();
        let (h, c) = send(&mut a, b"target");

        for index in 0..c.len() {
            let mut bad = c.clone();
            bad[index] ^= 0x01;
            recv_fails(&b, &h, &bad, &mut fresh, RatchetError::Auth);
        }
        recv_fails(&b, &h, &c[..c.len() - 1], &mut fresh, RatchetError::Auth);
        recv_fails(&b, &h, &[], &mut fresh, RatchetError::Auth);
        let mut longer = c.clone();
        longer.push(0);
        recv_fails(&b, &h, &longer, &mut fresh, RatchetError::Auth);

        let mut tampered = vec![];
        let mut t = h.clone();
        t.pn ^= 1;
        tampered.push(t);
        let mut t = h.clone();
        t.pn = 7;
        tampered.push(t);
        let mut t = h.clone();
        t.n += 1;
        tampered.push(t);
        let mut t = h.clone();
        t.init = Some(Init {
            ek_pub: h32("other ek"),
            hello_id: None,
        });
        tampered.push(t);
        let mut t = h.clone();
        t.ratchet_pub[0] ^= 1;
        tampered.push(t);
        for t in &tampered {
            recv_fails(&b, t, &c, &mut fresh, RatchetError::Auth);
        }
        // The receiver is intact: the genuine message still decrypts.
        assert_eq!(recv(&mut b, &h, &c, &mut fresh).unwrap(), b"target");
    }
}

#[test]
fn header_tamper_on_first_flight_and_init_block_are_bound() {
    let w = World::new("first-flight", true);
    let mut fresh = Fresh::new("first-flight");
    let mut a = w.alice();
    let (h, c) = send(&mut a, b"hi");
    let b = w.bob(&h);
    let mut t = h.clone();
    t.init = None;
    recv_fails(&b, &t, &c, &mut fresh, RatchetError::Auth);
    let mut t = h.clone();
    t.init = Some(Init {
        ek_pub: h.init.unwrap().ek_pub,
        hello_id: Some(8),
    });
    recv_fails(&b, &t, &c, &mut fresh, RatchetError::Auth);
    let mut t = h.clone();
    t.pn = 1;
    recv_fails(&b, &t, &c, &mut fresh, RatchetError::Auth);
    // A responder derived with a different associated data cannot open it either.
    let mut other = w.bob(&h).clone();
    other.ad[0] ^= 1;
    recv_fails(&other, &h, &c, &mut fresh, RatchetError::Auth);
    let mut ok = b.clone();
    assert_eq!(recv(&mut ok, &h, &c, &mut fresh).unwrap(), b"hi");
}

#[test]
fn low_order_ratchet_key_is_rejected_before_any_state_change() {
    let (mut a, b, mut fresh, _) = established(true, "loworder");
    let (h, c) = send(&mut a, b"x");
    let mut zero = h.clone();
    zero.ratchet_pub = [0; 32];
    recv_fails(&b, &zero, &c, &mut fresh, RatchetError::Malformed);
    // The point of order 1 (u = 1) and a small-order point.
    let mut one = h.clone();
    one.ratchet_pub = [0; 32];
    one.ratchet_pub[0] = 1;
    recv_fails(&b, &one, &c, &mut fresh, RatchetError::Malformed);
}

#[test]
fn receiving_on_the_initial_ratchet_key_without_a_chain_is_malformed() {
    let w = World::new("nochain", true);
    let mut fresh = Fresh::new("nochain");
    let a = w.alice();
    // A header carrying the key Alice already knows as DHr, but she has no receiving chain.
    let dhr = a.remote_ratchet_public().unwrap();
    for n in [0, 5] {
        let h = Header {
            ratchet_pub: dhr,
            pn: 0,
            n,
            init: None,
        };
        recv_fails(&a, &h, &[0; 40], &mut fresh, RatchetError::Malformed);
    }
}

#[test]
fn counters_do_not_wrap() {
    let (mut a, mut b, mut fresh, _) = established(true, "overflow");
    a.ns = u32::MAX;
    assert_eq!(a.encrypt(b"x").err(), Some(RatchetError::Malformed));
    // Receiving the very last message number would overflow Nr.
    let (h, c) = send(&mut b, b"y");
    let mut near = a.clone();
    near.nr = u32::MAX;
    let header = Header {
        ratchet_pub: h.ratchet_pub,
        pn: h.pn,
        n: u32::MAX,
        init: None,
    };
    near.dhr = Some(h.ratchet_pub);
    recv_fails(&near, &header, &c, &mut fresh, RatchetError::Malformed);
}

// ---- (c) limits and eviction ---------------------------------------------------------------------

#[test]
fn skip_limit_boundary() {
    let (mut a, b, mut fresh, _) = established(true, "skiplimit");
    let msgs: Vec<_> = (0..1003).map(|_| send(&mut a, b"p")).collect();
    // Gap of 1001 (message number 1001 with Nr = 0).
    recv_fails(
        &b,
        &msgs[1001].0,
        &msgs[1001].1,
        &mut fresh,
        RatchetError::SkipLimit,
    );
    recv_fails(
        &b,
        &msgs[1002].0,
        &msgs[1002].1,
        &mut fresh,
        RatchetError::SkipLimit,
    );
    // Exactly MAX_SKIP succeeds and stores 1000 keys.
    let mut ok = b.clone();
    recv(&mut ok, &msgs[1000].0, &msgs[1000].1, &mut fresh).unwrap();
    assert_eq!(ok.skipped_len(), 1000);
    assert_eq!(ok.nr(), 1001);
    // The first of the run still decrypts from the store.
    recv(&mut ok, &msgs[0].0, &msgs[0].1, &mut fresh).unwrap();
    recv(&mut ok, &msgs[1002].0, &msgs[1002].1, &mut fresh).unwrap();
}

#[test]
fn skip_limit_also_applies_to_the_previous_chain_length() {
    for (count, expect_ok) in [(1001_usize, true), (1003, false)] {
        let (mut a, mut b, mut fresh, _) = established(true, "pn-limit");
        let first: Vec<_> = (0..count).map(|_| send(&mut a, b"x")).collect();
        recv(&mut b, &first[0].0, &first[0].1, &mut fresh).unwrap(); // Nr = 1
        let reply = send(&mut b, b"reply");
        recv(&mut a, &reply.0, &reply.1, &mut fresh).unwrap();
        let next = send(&mut a, b"new chain");
        assert_eq!(next.0.pn as usize, count);
        if expect_ok {
            recv(&mut b, &next.0, &next.1, &mut fresh).unwrap();
            assert_eq!(b.skipped_len(), 1000);
        } else {
            recv_fails(&b, &next.0, &next.1, &mut fresh, RatchetError::SkipLimit);
        }
    }
}

#[test]
fn eviction_drops_the_oldest_keys_first() {
    let (mut a, mut b, mut fresh, _) = established(true, "evict");
    let msgs: Vec<_> = (0..3001).map(|_| send(&mut a, b"e")).collect();
    recv(&mut b, &msgs[1000].0, &msgs[1000].1, &mut fresh).unwrap(); // stores 0..=999
    recv(&mut b, &msgs[2000].0, &msgs[2000].1, &mut fresh).unwrap(); // stores 1001..=1999
    assert_eq!(b.skipped_len(), 1999);
    recv(&mut b, &msgs[3000].0, &msgs[3000].1, &mut fresh).unwrap(); // stores 2001..=2999, evicts
    assert_eq!(b.skipped_len(), MAX_STORED_SKIPPED);
    // Dropped: the oldest 998 numbers 0..=997.
    for i in [0, 1, 500, 997] {
        recv_fails(&b, &msgs[i].0, &msgs[i].1, &mut fresh, RatchetError::Auth);
    }
    // Kept: the oldest survivor and the newest stored key.
    for i in [998, 999, 1001, 2999] {
        let mut copy = b.clone();
        assert_eq!(
            recv(&mut copy, &msgs[i].0, &msgs[i].1, &mut fresh).unwrap(),
            b"e"
        );
    }
    // The list is ordered oldest first.
    let ns: Vec<u32> = b.skipped.iter().map(|e| e.n).collect();
    assert_eq!(ns.first(), Some(&998));
    assert_eq!(ns.last(), Some(&2999));
    assert!(ns.windows(2).all(|w| w[0] < w[1]));
}

// ---- (d) a key is never used twice ---------------------------------------------------------------

#[test]
fn message_keys_and_nonces_are_never_reused() {
    clear_hooks();
    let (mut a, mut b, mut fresh, _) = established(true, "uniq");
    let mut seen = std::collections::HashSet::new();
    let mut inflight_a = vec![];
    let mut inflight_b = vec![];
    for round in 0..100 {
        for _ in 0..(round % 4 + 1) {
            let m = send(&mut a, b"same plaintext every time");
            assert!(seen.insert(m.1.clone()), "ciphertext repeated");
            inflight_a.push(m);
        }
        for _ in 0..(round % 3 + 1) {
            let m = send(&mut b, b"same plaintext every time");
            assert!(seen.insert(m.1.clone()), "ciphertext repeated");
            inflight_b.push(m);
        }
        // Deliver the newest first, then the rest in reverse.
        while let Some((h, c)) = inflight_a.pop() {
            recv(&mut b, &h, &c, &mut fresh).unwrap();
        }
        while let Some((h, c)) = inflight_b.pop() {
            recv(&mut a, &h, &c, &mut fresh).unwrap();
        }
    }
    assert_keys_never_reused();
    let sent = hook::ENCRYPTED.with(|k| k.borrow().len());
    let got = hook::DECRYPTED.with(|k| k.borrow().len());
    assert!(sent > 300);
    // Every sent message except the final handshake was delivered exactly once.
    assert_eq!(sent, got);
}

// ---- (e) forward secrecy -------------------------------------------------------------------------

struct Rec {
    header: Header,
    ciphertext: Vec<u8>,
    delivered: bool,
}

/// Every key a holder of `sessions` can derive going forward, as message keys.
fn attacker_message_keys(sessions: &[&Session], pubs: &[[u8; 32]]) -> Vec<[u8; 32]> {
    let mut values: Vec<[u8; 32]> = vec![];
    let mut roots = vec![];
    let mut secrets = vec![];
    for s in sessions {
        values.push(*s.rk);
        values.push(*s.dhs_sec);
        roots.push(*s.rk);
        secrets.push(*s.dhs_sec);
        for ck in [&s.cks, &s.ckr].into_iter().flatten() {
            values.push(**ck);
        }
        for entry in &s.skipped {
            values.push(*entry.mk);
        }
    }
    let mut out = values.clone();
    let walk = |start: [u8; 32], out: &mut Vec<[u8; 32]>| {
        let mut ck = start;
        for _ in 0..40 {
            let (mk, next) = kdf_ck(&ck).unwrap();
            out.push(*mk);
            ck = *next;
        }
    };
    for v in &values {
        walk(*v, &mut out);
    }
    // Root steps with every secret against every public key seen on the wire.
    for root in &roots {
        for secret in &secrets {
            for public in pubs {
                if let Ok(shared) = dh(secret, public) {
                    let (rk2, ck2) = kdf_rk(root, &shared).unwrap();
                    out.push(*rk2);
                    walk(*ck2, &mut out);
                    walk(*rk2, &mut out);
                }
            }
        }
    }
    out
}

fn openable(keys: &[[u8; 32]], ad: &[u8; AD_BYTES], recs: &[Rec]) -> Vec<bool> {
    let mut opened = vec![false; recs.len()];
    for mk in keys {
        let (key, nonce) = msg_keys(mk).unwrap();
        for (i, rec) in recs.iter().enumerate() {
            let ad_bytes = aead_ad(ad, &rec.header.to_bytes());
            if aead_decrypt(&key, &nonce, &ad_bytes, &rec.ciphertext).is_ok() {
                opened[i] = true;
            }
        }
    }
    opened
}

#[test]
fn forward_secrecy_after_full_state_compromise() {
    for hello in [true, false] {
        let w = World::new("fs", hello);
        let mut fresh = Fresh::new("fs");
        let mut a = w.alice();
        let a_initial = a.clone();
        let mut b: Option<Session> = None;
        let mut recs: Vec<Rec> = vec![];
        let mut sent = 0;
        let mut round = 0;
        while sent < 30 {
            // Alice: two messages every third round, otherwise one.
            let mut batch = vec![];
            for _ in 0..(if round % 3 == 0 { 2 } else { 1 }) {
                let (h, c) = send(&mut a, format!("alice {sent}").as_bytes());
                sent += 1;
                recs.push(Rec {
                    header: h,
                    ciphertext: c,
                    delivered: false,
                });
                batch.push(recs.len() - 1);
            }
            if round == 3 {
                batch.remove(0); // the first of the pair is lost for good
            }
            batch.reverse(); // newest first
            for index in batch {
                let rec = &mut recs[index];
                if b.is_none() {
                    b = Some(w.bob(&rec.header));
                }
                recv(
                    b.as_mut().unwrap(),
                    &rec.header,
                    &rec.ciphertext,
                    &mut fresh,
                )
                .unwrap();
                rec.delivered = true;
            }
            // Bob replies, in pairs every other round, one lost in round 6.
            let mut batch = vec![];
            for _ in 0..(if round % 2 == 0 { 2 } else { 1 }) {
                let (h, c) = send(b.as_mut().unwrap(), format!("bob {sent}").as_bytes());
                sent += 1;
                recs.push(Rec {
                    header: h,
                    ciphertext: c,
                    delivered: false,
                });
                batch.push(recs.len() - 1);
            }
            if round == 6 && batch.len() == 2 {
                batch.remove(0);
            }
            batch.reverse();
            for index in batch {
                let rec = &mut recs[index];
                recv(&mut a, &rec.header, &rec.ciphertext, &mut fresh).unwrap();
                rec.delivered = true;
            }
            round += 1;
        }
        let b = b.unwrap();
        assert!(
            recs.iter().any(|r| !r.delivered),
            "the test needs undelivered messages"
        );
        assert!(
            a.skipped_len() + b.skipped_len() > 0,
            "the test needs stored skipped keys"
        );

        let mut pubs: Vec<[u8; 32]> = recs.iter().map(|r| r.header.ratchet_pub).collect();
        pubs.extend([a.ratchet_public(), b.ratchet_public()]);
        pubs.extend(a.remote_ratchet_public());
        pubs.extend(b.remote_ratchet_public());
        pubs.push(x25519_public_key(&w.ik_b));
        pubs.push(x25519_public_key(&w.hk_b));
        let keys = attacker_message_keys(&[&a, &b], &pubs);
        assert!(keys.len() > 1000);
        let opened = openable(&keys, &w.ad, &recs);
        for (i, rec) in recs.iter().enumerate() {
            if rec.delivered {
                assert!(
                    !opened[i],
                    "delivered message {i} opened with end-state keys"
                );
            }
        }
        // The only messages the final state can open are ones never delivered (their keys are
        // still held, which is inherent).
        assert!(opened.iter().zip(&recs).all(|(o, r)| !*o || !r.delivered));

        // Control: the harness does detect a key that is genuinely derivable. Alice's initial
        // sending chain opens her first message.
        let control = attacker_message_keys(&[&a_initial], &[]);
        let control_open = openable(&control, &w.ad, &recs);
        assert!(
            control_open[0],
            "harness failed to open a message with a legitimate key"
        );
        // Stored skipped keys open exactly the messages they belong to.
        let skipped_keys: Vec<[u8; 32]> = a
            .skipped
            .iter()
            .chain(b.skipped.iter())
            .map(|e| *e.mk)
            .collect();
        let skipped_open = openable(&skipped_keys, &w.ad, &recs);
        for (i, rec) in recs.iter().enumerate() {
            if skipped_open[i] {
                assert!(!rec.delivered);
            }
        }
        assert_eq!(
            skipped_open.iter().filter(|o| **o).count(),
            skipped_keys.len()
        );
    }
}

// ---- (f) randomised properties -------------------------------------------------------------------

struct PropMsg {
    from_a: bool,
    header: Header,
    ciphertext: Vec<u8>,
    plaintext: Vec<u8>,
    delivered: bool,
    lost: bool,
}

fn run_property_scenario(seed: u64, in_order: bool) {
    clear_hooks();
    let mut rng = Rng::new(seed);
    let hello = rng.below(2) == 0;
    let w = World::new(&format!("prop{seed}"), hello);
    let mut fresh = Fresh::new(&format!("prop{seed}"));
    let mut a = w.alice();
    let mut b: Option<Session> = None;
    let mut msgs: Vec<PropMsg> = vec![];
    let nops = 5 + rng.below(56);
    let mut seen_cts = std::collections::HashSet::new();

    let deliver = |msgs: &mut Vec<PropMsg>,
                   a: &mut Session,
                   b: &mut Option<Session>,
                   fresh: &mut Fresh,
                   index: usize,
                   tamper: u64| {
        let msg = &msgs[index];
        let mut header = msg.header.clone();
        let mut ciphertext = msg.ciphertext.clone();
        let tampered = tamper != 0;
        match tamper {
            1 => {
                let at = ciphertext.len() - 1;
                ciphertext[at] ^= 0x80;
            }
            2 if msg.from_a && b.is_some() => header.pn ^= 3,
            2 if !msg.from_a => header.pn ^= 3,
            _ => {}
        }
        let tampered = tampered && (header != msg.header || ciphertext != msg.ciphertext);
        if msg.from_a && b.is_none() {
            *b = Some(w.bob(&header));
        }
        let target: &mut Session = if msg.from_a { b.as_mut().unwrap() } else { a };
        let before = target.to_json();
        match target.decrypt(&header, &ciphertext, fresh.next()) {
            Ok((next, plaintext)) => {
                assert!(
                    !tampered && !msg.delivered,
                    "accepted a tampered or duplicate message"
                );
                assert_eq!(&plaintext[..], &msg.plaintext[..]);
                *target = next;
                msgs[index].delivered = true;
            }
            Err(error) => {
                assert_eq!(*before, *target.to_json(), "state changed on error {error}");
                if tampered || msg.delivered {
                    assert_eq!(error, RatchetError::Auth, "wrong error for seed {seed}");
                } else {
                    panic!("an honest in-limit message failed with {error} (seed {seed})");
                }
            }
        }
    };

    for _ in 0..nops {
        let choice = rng.below(100);
        if choice < 45 {
            let b_can_send = b.as_ref().is_some_and(|s| s.can_send());
            let from_a = rng.below(2) == 0 || !b_can_send;
            let len = rng.below(40) as usize;
            let plaintext: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            let sender = if from_a { &mut a } else { b.as_mut().unwrap() };
            let (header, ciphertext) = send(sender, &plaintext);
            assert!(seen_cts.insert(ciphertext.clone()), "ciphertext repeated");
            let lost = !in_order && rng.below(100) < 15;
            msgs.push(PropMsg {
                from_a,
                header,
                ciphertext,
                plaintext,
                delivered: false,
                lost,
            });
        } else if !msgs.is_empty() {
            if in_order {
                // Oldest undelivered message of a random direction.
                let want_a = rng.below(2) == 0;
                let pick = msgs
                    .iter()
                    .position(|m| !m.delivered && m.from_a == want_a)
                    .or_else(|| msgs.iter().position(|m| !m.delivered));
                if let Some(index) = pick {
                    deliver(&mut msgs, &mut a, &mut b, &mut fresh, index, 0);
                }
            } else {
                let index = rng.below(msgs.len() as u64) as usize;
                if msgs[index].lost {
                    continue;
                }
                let tamper = if rng.below(8) == 0 {
                    1 + rng.below(2)
                } else {
                    0
                };
                deliver(&mut msgs, &mut a, &mut b, &mut fresh, index, tamper);
            }
        }
    }
    // Flush: everything not lost is delivered, in order or in a shuffled order.
    let mut order: Vec<usize> = (0..msgs.len())
        .filter(|&i| !msgs[i].delivered && !msgs[i].lost)
        .collect();
    if !in_order {
        for i in (1..order.len()).rev() {
            let j = rng.below(i as u64 + 1) as usize;
            order.swap(i, j);
        }
    }
    for index in order {
        // Bob can only be created by an Alice message; a flush of his messages needs him to exist.
        deliver(&mut msgs, &mut a, &mut b, &mut fresh, index, 0);
        // Re-delivering is a duplicate that must fail with Auth and change nothing.
        deliver(&mut msgs, &mut a, &mut b, &mut fresh, index, 0);
    }
    for m in &msgs {
        assert!(
            m.delivered || m.lost,
            "an honest message was never delivered (seed {seed})"
        );
    }
    if in_order {
        assert!(msgs.iter().all(|m| m.delivered));
    }
    assert_keys_never_reused();
}

#[test]
fn random_scenarios_in_order_deliver_everything() {
    for seed in 0..150 {
        run_property_scenario(seed, true);
    }
}

#[test]
fn random_scenarios_with_loss_duplication_and_reordering() {
    for seed in 1000..1250 {
        run_property_scenario(seed, false);
    }
}

// ---- (g) header strictness -----------------------------------------------------------------------

fn sample_headers() -> Vec<Header> {
    vec![
        Header {
            ratchet_pub: h32("rp"),
            pn: 3,
            n: 9,
            init: None,
        },
        Header {
            ratchet_pub: h32("rp2"),
            pn: u32::MAX,
            n: 0,
            init: Some(Init {
                ek_pub: h32("ek"),
                hello_id: None,
            }),
        },
        Header {
            ratchet_pub: h32("rp3"),
            pn: 0,
            n: u32::MAX,
            init: Some(Init {
                ek_pub: h32("ek"),
                hello_id: Some(u64::MAX),
            }),
        },
    ]
}

#[test]
fn header_round_trip_and_exact_layout() {
    for header in sample_headers() {
        let bytes = header.to_bytes();
        assert_eq!(Header::from_bytes(&bytes).unwrap(), header);
        assert_eq!(&bytes[..32], &header.ratchet_pub);
        assert_eq!(&bytes[32..36], &header.pn.to_be_bytes());
        assert_eq!(&bytes[36..40], &header.n.to_be_bytes());
    }
    let lens: Vec<usize> = sample_headers()
        .iter()
        .map(|h| h.to_bytes().len())
        .collect();
    assert_eq!(lens, vec![41, 74, 82]);
    let with_hello = sample_headers()[2].to_bytes();
    assert_eq!(with_hello[40], 1);
    assert_eq!(with_hello[73], 1);
    assert_eq!(&with_hello[74..], &u64::MAX.to_be_bytes());
}

#[test]
fn malformed_headers_are_rejected() {
    for header in sample_headers() {
        let bytes = header.to_bytes();
        // Every truncation.
        for len in 0..bytes.len() {
            assert_eq!(
                Header::from_bytes(&bytes[..len]),
                Err(RatchetError::Malformed),
                "len {len}"
            );
        }
        // Trailing bytes.
        for extra in 1..=9 {
            let mut longer = bytes.clone();
            longer.extend(std::iter::repeat_n(0, extra));
            assert_eq!(Header::from_bytes(&longer), Err(RatchetError::Malformed));
        }
        // Every wrong value of every flag byte.
        let flag_positions: Vec<usize> = match bytes.len() {
            41 => vec![40],
            74 => vec![40, 73],
            _ => vec![40, 73],
        };
        for position in flag_positions {
            for value in 2..=255_u8 {
                let mut bad = bytes.clone();
                bad[position] = value;
                assert_eq!(Header::from_bytes(&bad), Err(RatchetError::Malformed));
            }
        }
    }
    // Flag flipped to a state that needs a different length.
    let mut bytes = sample_headers()[0].to_bytes();
    bytes[40] = 1;
    assert!(Header::from_bytes(&bytes).is_err());
    let mut bytes = sample_headers()[1].to_bytes();
    bytes[73] = 1;
    assert!(Header::from_bytes(&bytes).is_err());
    let mut bytes = sample_headers()[2].to_bytes();
    bytes[73] = 0;
    assert!(Header::from_bytes(&bytes).is_err());
    let mut bytes = sample_headers()[2].to_bytes();
    bytes[40] = 0;
    assert!(Header::from_bytes(&bytes).is_err());
    assert!(Header::from_bytes(&[]).is_err());
}

// ---- (h) serialisation ---------------------------------------------------------------------------

/// A session with an init block, stored skipped keys and a live receive chain.
fn rich_session(tag: &str) -> (Session, Fresh, Vec<(Header, Vec<u8>)>) {
    let w = World::new(tag, true);
    let mut fresh = Fresh::new(tag);
    let mut a = w.alice();
    let msgs: Vec<_> = (0..6)
        .map(|i| send(&mut a, format!("m{i}").as_bytes()))
        .collect();
    let mut b = w.bob(&msgs[0].0);
    recv(&mut b, &msgs[2].0, &msgs[2].1, &mut fresh).unwrap();
    recv(&mut b, &msgs[5].0, &msgs[5].1, &mut fresh).unwrap();
    assert!(b.skipped_len() > 0);
    // Alice still has her init block and no receive chain.
    assert!(a.has_init());
    (b, fresh, msgs)
}

#[test]
fn json_round_trip_equality_and_continued_use() {
    let (b, mut fresh, msgs) = rich_session("json");
    let text = b.to_json();
    let back = Session::from_json(&text).unwrap();
    assert_eq!(*back.to_json(), *text);
    assert_eq!(back.skipped_len(), b.skipped_len());
    assert_eq!(back.ratchet_public(), b.ratchet_public());
    assert_eq!(back.is_established(), b.is_established());
    // The skipped list is ordered oldest first in the JSON.
    let value: Value = serde_json::from_str(&text).unwrap();
    let ns: Vec<u64> = value["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["n"].as_u64().unwrap())
        .collect();
    assert_eq!(ns, vec![0, 1, 3, 4]);
    // Both copies behave identically.
    let secret = fresh.next();
    let (n1, p1) = b.decrypt(&msgs[1].0, &msgs[1].1, secret).unwrap();
    let (n2, p2) = back.decrypt(&msgs[1].0, &msgs[1].1, secret).unwrap();
    assert_eq!(*p1, *p2);
    assert_eq!(*n1.to_json(), *n2.to_json());
    // Alice, with an init block and no receive chain, also round trips (nulls everywhere).
    let w = World::new("json-a", false);
    let a = w.alice();
    let text = a.to_json();
    assert_eq!(*Session::from_json(&text).unwrap().to_json(), *text);
    assert!(Session::from_json(&text).unwrap().has_init());
}

fn mutated(text: &str, edit: impl FnOnce(&mut serde_json::Map<String, Value>)) -> String {
    let mut value: Value = serde_json::from_str(text).unwrap();
    edit(value.as_object_mut().unwrap());
    value.to_string()
}

#[test]
fn json_is_strictly_validated() {
    let (b, _, _) = rich_session("json-strict");
    let good = b.to_json().to_string();
    assert!(Session::from_json(&good).is_ok());
    let reject = |bad: String, what: &str| {
        assert_eq!(
            Session::from_json(&bad).err(),
            Some(RatchetError::Malformed),
            "{what}"
        );
    };

    // Version.
    for version in [
        json!(0),
        json!(1),
        json!(3),
        json!(-1),
        json!("1"),
        json!(1.5),
        Value::Null,
    ] {
        reject(
            mutated(&good, |m| {
                m.insert("version".into(), version);
            }),
            "version",
        );
    }
    // Missing and unknown fields, at every level.
    let value: Value = serde_json::from_str(&good).unwrap();
    for key in value.as_object().unwrap().keys() {
        let key = key.clone();
        reject(
            mutated(&good, |m| {
                m.remove(&key);
            }),
            &format!("missing {key}"),
        );
    }
    reject(
        mutated(&good, |m| {
            m.insert("extra".into(), json!(1));
        }),
        "unknown field",
    );
    reject(
        mutated(&good, |m| {
            m["skipped"].as_array_mut().unwrap()[0]
                .as_object_mut()
                .unwrap()
                .insert("extra".into(), json!(1));
        }),
        "unknown field in skipped entry",
    );
    reject(
        mutated(&good, |m| {
            m["skipped"].as_array_mut().unwrap()[0]
                .as_object_mut()
                .unwrap()
                .remove("mk");
        }),
        "missing field in skipped entry",
    );
    let (a_text, a) = {
        let a = World::new("json-init", true).alice();
        (a.to_json().to_string(), a)
    };
    assert!(a.has_init());
    reject(
        mutated(&a_text, |m| {
            m["init"]
                .as_object_mut()
                .unwrap()
                .insert("extra".into(), json!(1));
        }),
        "unknown field in init",
    );
    reject(
        mutated(&a_text, |m| {
            m["init"].as_object_mut().unwrap().remove("hello_id");
        }),
        "missing hello_id",
    );
    reject(
        mutated(&a_text, |m| {
            m["init"]
                .as_object_mut()
                .unwrap()
                .insert("hello_id".into(), json!(-1));
        }),
        "negative hello_id",
    );

    // Hex fields: wrong length, uppercase, non-hex, wrong type.
    for key in ["dhs_sec", "rk", "dhr", "cks", "ckr", "ad"] {
        let current = value[key].as_str().map(str::to_string);
        let Some(current) = current else { continue };
        reject(
            mutated(&good, |m| {
                m.insert(key.into(), json!(&current[..current.len() - 2]));
            }),
            key,
        );
        reject(
            mutated(&good, |m| {
                m.insert(key.into(), json!(format!("{current}00")));
            }),
            key,
        );
        reject(
            mutated(&good, |m| {
                m.insert(
                    key.into(),
                    json!(format!("{}zz", &current[..current.len() - 2])),
                );
            }),
            key,
        );
        reject(
            mutated(&good, |m| {
                m.insert(key.into(), json!(""));
            }),
            key,
        );
        reject(
            mutated(&good, |m| {
                m.insert(key.into(), json!(7));
            }),
            key,
        );
        let upper = current.to_uppercase();
        if upper != current {
            reject(
                mutated(&good, |m| {
                    m.insert(key.into(), json!(upper));
                }),
                key,
            );
        }
    }
    for field in ["dh_pub", "mk"] {
        let current = value["skipped"][0][field].as_str().unwrap().to_string();
        reject(
            mutated(&good, |m| {
                m["skipped"][0][field] = json!(&current[..current.len() - 1]);
            }),
            field,
        );
    }
    // Counters out of range or of the wrong type.
    for key in ["ns", "nr", "pn"] {
        for bad in [json!(-1), json!(4_294_967_296_u64), json!("1"), json!(1.5)] {
            reject(
                mutated(&good, |m| {
                    m.insert(key.into(), bad);
                }),
                key,
            );
        }
    }
    reject(
        mutated(&good, |m| {
            m["skipped"][0]["n"] = json!(4_294_967_296_u64);
        }),
        "skipped n",
    );
    reject(
        mutated(&good, |m| {
            m.insert("received".into(), json!(1));
        }),
        "received type",
    );
    // Syntax.
    reject(format!("{good}x"), "trailing garbage");
    reject(String::new(), "empty");
    reject("null".into(), "null");
    reject(good[..good.len() - 1].to_string(), "truncated");
}

#[test]
fn json_skipped_count_limit() {
    let (b, _, _) = rich_session("json-count");
    let good = b.to_json().to_string();
    let entry = |i: u32| json!({"dh_pub": hex::encode(h32("p")), "n": i, "mk": hex::encode(h32(&format!("k{i}")))});
    let with_count = |count: u32| {
        mutated(&good, |m| {
            m.insert(
                "skipped".into(),
                Value::Array((0..count).map(entry).collect()),
            );
        })
    };
    assert!(Session::from_json(&with_count(0)).is_ok());
    assert!(Session::from_json(&with_count(MAX_STORED_SKIPPED as u32)).is_ok());
    assert_eq!(
        Session::from_json(&with_count(MAX_STORED_SKIPPED as u32 + 1)).err(),
        Some(RatchetError::Malformed)
    );
    assert_eq!(
        Session::from_json(&with_count(5000)).err(),
        Some(RatchetError::Malformed)
    );
}

#[test]
fn session_debug_does_not_leak_secrets() {
    let (b, _, _) = rich_session("debug");
    let text = format!("{b:?}");
    for secret in [*b.rk, *b.dhs_sec] {
        assert!(!text.contains(&hex::encode(secret)));
    }
    assert!(text.contains("redacted"));
}

#[test]
fn error_names_match_the_transcript_format() {
    assert_eq!(RatchetError::Auth.name(), "auth");
    assert_eq!(RatchetError::SkipLimit.name(), "skip_limit");
    assert_eq!(RatchetError::Malformed.name(), "malformed");
    assert_eq!(RatchetError::NoChain.name(), "no_chain");
}

// ---- accept_first_flight and confirmed() ---------------------------------------------------------

impl World {
    fn accept(
        &self,
        header: &Header,
        ciphertext: &[u8],
        fresh: &mut Fresh,
    ) -> Result<(Session, Zeroizing<Vec<u8>>), RatchetError> {
        accept_first_flight(
            &self.ik_b,
            self.hello.then_some(self.hk_b),
            &x25519_public_key(&self.ik_a),
            self.ad,
            header,
            ciphertext,
            fresh.next(),
        )
    }
}

#[test]
fn accepted_first_flight_session_holds_no_identity_or_hello_secret() {
    for hello in [true, false] {
        for first in [0_usize, 2] {
            let w = World::new("accept", hello);
            let mut fresh = Fresh::new("accept");
            let mut a = w.alice();
            let msgs: Vec<_> = (0..3)
                .map(|i| send(&mut a, format!("m{i}").as_bytes()))
                .collect();
            let (mut b, plaintext) = w
                .accept(&msgs[first].0, &msgs[first].1, &mut fresh)
                .unwrap();
            assert_eq!(&plaintext[..], format!("m{first}").as_bytes());
            let json = b.to_json().to_string();
            for (name, secret) in [("identity", w.ik_b), ("hello", w.hk_b)] {
                assert!(
                    !json.contains(&hex::encode(secret)),
                    "{name} secret found in the session (hello={hello})"
                );
            }
            // Neither initial ratchet public key (hello public key or identity public key) remains
            // as our ratchet key either.
            assert_ne!(b.ratchet_public(), x25519_public_key(&w.hk_b));
            assert_ne!(b.ratchet_public(), x25519_public_key(&w.ik_b));
            assert_ne!(*b.dhs_sec, w.hk_b);
            assert_ne!(*b.dhs_sec, w.ik_b);
            // The session is fully usable: remaining messages come from the skipped store or chain.
            for (i, m) in msgs.iter().enumerate().filter(|(i, _)| *i != first) {
                assert_eq!(
                    recv(&mut b, &m.0, &m.1, &mut fresh).unwrap(),
                    format!("m{i}").as_bytes()
                );
            }
            let (h, c) = send(&mut b, b"reply");
            assert_eq!(recv(&mut a, &h, &c, &mut fresh).unwrap(), b"reply");
        }
    }
}

#[test]
fn failed_first_delivery_returns_no_session() {
    for hello in [true, false] {
        let w = World::new("accept-fail", hello);
        let mut fresh = Fresh::new("accept-fail");
        let mut a = w.alice();
        let (h, c) = send(&mut a, b"first");
        let (h1, c1) = send(&mut a, b"second");
        let ik_a_pub = x25519_public_key(&w.ik_a);
        let accept =
            |header: &Header, ct: &[u8], hk: Option<[u8; 32]>, ik: &[u8; 32], f: &mut Fresh| {
                accept_first_flight(ik, hk, &ik_a_pub, w.ad, header, ct, f.next())
            };
        let hk = w.hello.then_some(w.hk_b);
        // Tampered ciphertext, tampered header, wrong associated data.
        let mut bad = c.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert_eq!(
            accept(&h, &bad, hk, &w.ik_b, &mut fresh).err(),
            Some(RatchetError::Auth)
        );
        let mut t = h.clone();
        t.n += 1;
        assert_eq!(
            accept(&t, &c, hk, &w.ik_b, &mut fresh).err(),
            Some(RatchetError::Auth)
        );
        let mut t = h.clone();
        t.pn = 5;
        assert_eq!(
            accept(&t, &c, hk, &w.ik_b, &mut fresh).err(),
            Some(RatchetError::Auth)
        );
        // Wrong identity secret (and wrong hello secret).
        assert_eq!(
            accept(&h, &c, hk, &h32("not bob"), &mut fresh).err(),
            Some(RatchetError::Auth)
        );
        if hello {
            assert_eq!(
                accept(&h, &c, Some(h32("wrong hello")), &w.ik_b, &mut fresh).err(),
                Some(RatchetError::Auth)
            );
            // hello_id names a hello key but the caller supplies none.
            assert_eq!(
                accept(&h, &c, None, &w.ik_b, &mut fresh).err(),
                Some(RatchetError::Malformed)
            );
        }
        // No init block at all.
        let mut t = h.clone();
        t.init = None;
        assert_eq!(
            accept(&t, &c, hk, &w.ik_b, &mut fresh).err(),
            Some(RatchetError::Malformed)
        );
        // Low-order keys.
        let mut t = h.clone();
        t.init = Some(Init {
            ek_pub: [0; 32],
            hello_id: h.init.unwrap().hello_id,
        });
        assert_eq!(
            accept(&t, &c, hk, &w.ik_b, &mut fresh).err(),
            Some(RatchetError::Malformed)
        );
        let mut t = h.clone();
        t.ratchet_pub = [0; 32];
        assert_eq!(
            accept(&t, &c, hk, &w.ik_b, &mut fresh).err(),
            Some(RatchetError::Malformed)
        );
        // The genuine messages are still accepted afterwards (a failed attempt left no trace),
        // including the second message as the first delivery.
        assert!(accept(&h1, &c1, hk, &w.ik_b, &mut fresh).is_ok());
        assert!(accept(&h, &c, hk, &w.ik_b, &mut fresh).is_ok());
    }
}

#[test]
fn replayed_first_flight_is_never_confirmed() {
    for hello in [true, false] {
        let w = World::new("replay", hello);
        let mut fresh = Fresh::new("replay");
        let mut a = w.alice();
        let (h, c) = send(&mut a, b"first");
        let (s1, _) = w.accept(&h, &c, &mut fresh).unwrap();
        let (mut s2, _) = w.accept(&h, &c, &mut fresh).unwrap();
        for s in [&s1, &s2] {
            assert!(s.is_established() && !s.confirmed());
        }
        // Even after the responder sends and receives more first-chain traffic.
        let (h2, c2) = send(&mut a, b"second");
        recv(&mut s2, &h2, &c2, &mut fresh).unwrap();
        let _ = send(&mut s2, b"reply");
        let (h3, c3) = send(&mut a, b"third");
        recv(&mut s2, &h3, &c3, &mut fresh).unwrap();
        assert!(!s2.confirmed());
        assert_eq!(s2.nr(), 3);
    }
}

#[test]
fn confirmation_follows_the_peer_answering_our_fresh_key() {
    for hello in [true, false] {
        let w = World::new("confirm", hello);
        let mut fresh = Fresh::new("confirm");
        let mut a = w.alice();
        assert!(!a.confirmed());
        let (h0, c0) = send(&mut a, b"a0");
        let (h1, c1) = send(&mut a, b"a1");
        let (mut b, _) = w.accept(&h0, &c0, &mut fresh).unwrap();
        assert!(!b.confirmed());
        // Bob replies; Bob has now sent but nothing new has arrived.
        let (hb, cb) = send(&mut b, b"b0");
        assert!(!b.confirmed());
        // An old-chain message from Alice (no DH step) does not confirm him.
        recv(&mut b, &h1, &c1, &mut fresh).unwrap();
        assert!(!b.confirmed());
        // Alice receives the reply: DH step with Ns > 0, so she is confirmed.
        recv(&mut a, &hb, &cb, &mut fresh).unwrap();
        assert!(a.confirmed());
        // Alice's next message uses a new ratchet key: Bob is confirmed only now.
        let (h2, c2) = send(&mut a, b"a2");
        assert_ne!(h2.ratchet_pub, h1.ratchet_pub);
        assert!(!b.confirmed());
        recv(&mut b, &h2, &c2, &mut fresh).unwrap();
        assert!(b.confirmed());
        // A tampered message that would perform the step does not confirm.
        let (mut b2, _) = w.accept(&h0, &c0, &mut fresh).unwrap();
        let _ = send(&mut b2, b"b");
        let mut bad = c2.clone();
        bad[0] ^= 1;
        assert!(b2.decrypt(&h2, &bad, fresh.next()).is_err());
        assert!(!b2.confirmed());
    }
}

#[test]
fn bob_who_never_sent_is_not_confirmed_by_a_new_ratchet_key() {
    let w = World::new("never-sent", true);
    let mut fresh = Fresh::new("never-sent");
    // Same fresh-secret sequence, so the quiet copy below holds the same ratchet keys as Bob.
    let mut fresh_quiet = Fresh::new("never-sent");
    let mut a = w.alice();
    let (h0, c0) = send(&mut a, b"a0");
    let (mut b, _) = w.accept(&h0, &c0, &mut fresh).unwrap();
    let (hb, cb) = send(&mut b, b"b0"); // gives Alice a ratchet key
    recv(&mut a, &hb, &cb, &mut fresh).unwrap();
    let (h1, c1) = send(&mut a, b"a1");
    // A copy of Bob that never replied (Ns = 0 on the step) is not confirmed by a1.
    let (mut quiet, _) = w.accept(&h0, &c0, &mut fresh_quiet).unwrap();
    recv(&mut quiet, &h1, &c1, &mut fresh_quiet).unwrap();
    assert!(!quiet.confirmed());
    recv(&mut b, &h1, &c1, &mut fresh).unwrap();
    assert!(b.confirmed());
}

#[test]
fn confirmed_flag_round_trips_through_json() {
    let (a, b, _, _) = established(true, "confirmed-json");
    assert!(a.confirmed());
    let back = Session::from_json(&a.to_json()).unwrap();
    assert!(back.confirmed());
    assert_eq!(*back.to_json(), *a.to_json());
    let value: Value = serde_json::from_str(&a.to_json()).unwrap();
    assert_eq!(value["confirmed"], json!(true));
    // Bob in `established` has replied but not yet been answered.
    assert!(!b.confirmed());
    let back = Session::from_json(&b.to_json()).unwrap();
    assert!(!back.confirmed());
    let flipped = mutated(&b.to_json(), |m| {
        m.insert("confirmed".into(), json!("true"));
    });
    assert_eq!(
        Session::from_json(&flipped).err(),
        Some(RatchetError::Malformed)
    );
}
