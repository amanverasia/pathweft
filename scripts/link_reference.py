#!/usr/bin/env python3
"""Independent Python reference implementation for Protected Links v1 (docs/protected-links-spec.md).

Standard library only. Reuses RFC-checked X25519 / HKDF / XChaCha20-Poly1305 primitives from
ratchet_reference.py and Identity v2 / Ed25519 group arithmetic from identity_v2_reference.py,
and adds RFC 8032 Ed25519 signing/verification verified against RFC 8032 section 7.1 vectors.

Usage:
  python3 scripts/link_reference.py
  python3 scripts/link_reference.py --write crates/pathweft-core/tests/vectors/protected_links_v1.json
  python3 scripts/link_reference.py --check crates/pathweft-core/tests/vectors/protected_links_v1.json
"""
import argparse
import hashlib
import hmac
import json
import pathlib
import struct
import sys

from identity_v2_reference import (
    D,
    G,
    Q,
    _add,
    _mul,
    ed25519_public,
    identity,
    self_check as id_self_check,
)
from ratchet_reference import (
    hkdf,
    self_check as ratchet_self_check,
    x25519,
    x25519_public,
    xchacha20poly1305_decrypt,
    xchacha20poly1305_encrypt,
)

# =================================================================================================
# Ed25519 signing / verification (RFC 8032 sections 5.1.3, 5.1.6, 5.1.7)
# =================================================================================================

L = 2**252 + 27742317777372353535851937790883648493


def _encode_point(p):
    x, y, z, _ = p
    zi = pow(z, Q - 2, Q)
    x = x * zi % Q
    y = y * zi % Q
    return (y | ((x & 1) << 255)).to_bytes(32, "little")


def _decode_point(b):
    if len(b) != 32:
        return None
    y = int.from_bytes(b, "little")
    sign = y >> 255
    y &= (1 << 255) - 1
    if y >= Q:
        return None
    x2 = (y * y - 1) * pow(D * y * y + 1, Q - 2, Q) % Q
    if x2 == 0:
        if sign:
            return None
        return (0, y, 1, 0)
    x = pow(x2, (Q + 3) // 8, Q)
    if (x * x - x2) % Q != 0:
        x = x * pow(2, (Q - 1) // 4, Q) % Q
    if (x * x - x2) % Q != 0:
        return None
    if (x & 1) != sign:
        x = Q - x
    return (x, y, 1, x * y % Q)


def ed25519_sign(seed, msg):
    assert len(seed) == 32
    h = hashlib.sha512(seed).digest()
    a_bytes = bytearray(h[:32])
    a_bytes[0] &= 248
    a_bytes[31] &= 127
    a_bytes[31] |= 64
    a = int.from_bytes(a_bytes, "little")
    prefix = h[32:]
    pk = _encode_point(_mul(a, G))
    r = int.from_bytes(hashlib.sha512(prefix + msg).digest(), "little") % L
    r_bytes = _encode_point(_mul(r, G))
    k = int.from_bytes(hashlib.sha512(r_bytes + pk + msg).digest(), "little") % L
    s = (r + k * a) % L
    return r_bytes + s.to_bytes(32, "little")


def ed25519_verify(pk, msg, sig):
    if len(pk) != 32 or len(sig) != 64:
        return False
    a_pt = _decode_point(pk)
    if a_pt is None:
        return False
    r_bytes = sig[:32]
    r_pt = _decode_point(r_bytes)
    if r_pt is None:
        return False
    s = int.from_bytes(sig[32:], "little")
    if s >= L:
        return False
    k = int.from_bytes(hashlib.sha512(r_bytes + pk + msg).digest(), "little") % L
    lhs = _encode_point(_mul(s, G))
    rhs = _encode_point(_add(r_pt, _mul(k, a_pt)))
    return hmac.compare_digest(lhs, rhs)


# =================================================================================================
# Protected Links v1 constants & operations (docs/protected-links-spec.md sections 4-5)
# =================================================================================================

ZERO32 = b"\x00" * 32
ZERO128 = b"\x00" * 128

LINK_VERSION = 0x01
H1_DOMAIN = b"pathweft/link/h1/v1"
HS_R_INFO = b"pathweft/link/hs-r/v1"
AUTH_R_DOMAIN = b"pathweft/link/auth-r/v1"
H2_DOMAIN = b"pathweft/link/h2/v1"
HS_I_INFO = b"pathweft/link/hs-i/v1"
AUTH_I_DOMAIN = b"pathweft/link/auth-i/v1"
H3_DOMAIN = b"pathweft/link/h3/v1"
KEYS_INFO = b"pathweft/link/keys/v1"
REKEY_INFO = b"pathweft/link/rekey/v1"

RECORD_DATA = 0x01
RECORD_REKEY = 0x02
RECORD_CLOSE = 0x03

DIR_I2R = 0x00
DIR_R2I = 0x01


def _sha256(data):
    return hashlib.sha256(data).digest()


def _sign_domain(sign_seed, domain, msg):
    return ed25519_sign(sign_seed, domain + b"\x00" + msg)


def _verify_domain(sign_pub, domain, msg, sig):
    return ed25519_verify(sign_pub, domain + b"\x00" + msg, sig)


def _dh(sk, pk):
    out = x25519(sk, pk)
    assert out != ZERO32, "low-order X25519 shared secret"
    return out


def _record_nonce(dir_byte, epoch, counter):
    return bytes([dir_byte]) + b"\x00" * 7 + struct.pack(">QQ", epoch, counter)


def _seal_record(key, dir_byte, epoch, counter, rec_type, payload):
    pt = bytes([rec_type]) + payload
    ct_len = len(pt) + 16
    assert 17 <= ct_len <= 32785
    hdr = struct.pack(">H", ct_len)
    nonce = _record_nonce(dir_byte, epoch, counter)
    ct = xchacha20poly1305_encrypt(key, nonce, hdr, pt)
    return hdr + ct


def _open_record(key, dir_byte, epoch, counter, wire):
    ct_len = struct.unpack(">H", wire[:2])[0]
    assert ct_len == len(wire) - 2 and 17 <= ct_len <= 32785
    nonce = _record_nonce(dir_byte, epoch, counter)
    pt = xchacha20poly1305_decrypt(key, nonce, wire[:2], wire[2:])
    assert pt is not None, "record authentication failed"
    return pt[0], pt[1:]


def _rekey_step(old_key):
    return hkdf(old_key, b"\x01", REKEY_INFO, 32)


def run_case(name, i_seed, r_seed, sk_i, sk_r, i_public_relay, r_public_relay):
    _, i_sign_seed, i_x_pub, i_s_pub, _ = identity(i_seed)
    _, r_sign_seed, r_x_pub, r_s_pub, _ = identity(r_seed)
    i_pub = i_x_pub + i_s_pub
    r_pub = r_x_pub + r_s_pub

    # Msg 1
    e_i = x25519_public(sk_i)
    assert e_i != ZERO32
    msg1 = bytes([LINK_VERSION, 0x00]) + e_i
    assert len(msg1) == 34

    # Msg 2
    e_r = x25519_public(sk_r)
    assert e_r != ZERO32
    dh_r = _dh(sk_r, e_i)
    h1 = _sha256(H1_DOMAIN + b"\x00" + msg1 + bytes([LINK_VERSION]) + e_r)
    hs_r = hkdf(h1, dh_r, HS_R_INFO, 56)
    k_hs_r, n_hs_r = hs_r[:32], hs_r[32:56]
    if r_public_relay:
        sig_r = _sign_domain(r_sign_seed, AUTH_R_DOMAIN, h1 + r_pub)
        assert _verify_domain(r_s_pub, AUTH_R_DOMAIN, h1 + r_pub, sig_r)
        auth_r = b"\x01" + r_pub + sig_r
    else:
        auth_r = b"\x00" + ZERO128
    assert len(auth_r) == 129
    enc_auth_r = xchacha20poly1305_encrypt(k_hs_r, n_hs_r, h1, auth_r)
    assert len(enc_auth_r) == 145
    msg2 = bytes([LINK_VERSION]) + e_r + enc_auth_r
    assert len(msg2) == 178
    h2_r = _sha256(H2_DOMAIN + b"\x00" + h1 + enc_auth_r)

    # Initiator checks Msg 2 & sends Msg 3
    dh_i = _dh(sk_i, e_r)
    assert dh_i == dh_r
    dec_auth_r = xchacha20poly1305_decrypt(k_hs_r, n_hs_r, h1, enc_auth_r)
    assert dec_auth_r == auth_r
    h2 = _sha256(H2_DOMAIN + b"\x00" + h1 + enc_auth_r)
    assert h2 == h2_r
    hs_i = hkdf(h2, dh_i, HS_I_INFO, 56)
    k_hs_i, n_hs_i = hs_i[:32], hs_i[32:56]
    if i_public_relay:
        sig_i = _sign_domain(i_sign_seed, AUTH_I_DOMAIN, h2 + i_pub)
        assert _verify_domain(i_s_pub, AUTH_I_DOMAIN, h2 + i_pub, sig_i)
        auth_i = b"\x01" + i_pub + sig_i
    else:
        auth_i = b"\x00" + ZERO128
    assert len(auth_i) == 129
    enc_auth_i = xchacha20poly1305_encrypt(k_hs_i, n_hs_i, h2, auth_i)
    assert len(enc_auth_i) == 145
    msg3 = enc_auth_i
    dec_auth_i = xchacha20poly1305_decrypt(k_hs_i, n_hs_i, h2_r, msg3)
    assert dec_auth_i == auth_i

    h3 = _sha256(H3_DOMAIN + b"\x00" + h2 + msg3)
    okm = hkdf(h3, dh_i, KEYS_INFO, 64)
    k_i2r, k_r2i = okm[:32], okm[32:64]

    # Transport records with test threshold rekey_after_records = 2 on I -> R
    records = []

    # 1. I -> R DATA #1 (epoch 0, counter 0)
    pt1 = b"hello-protected-link-1"
    w1 = _seal_record(k_i2r, DIR_I2R, 0, 0, RECORD_DATA, pt1)
    assert _open_record(k_i2r, DIR_I2R, 0, 0, w1) == (RECORD_DATA, pt1)
    records.append(
        {
            "direction": "i_to_r",
            "kind": "data",
            "epoch": 0,
            "counter": 0,
            "payload": pt1.hex(),
            "wire": w1.hex(),
        }
    )

    # 2. R -> I DATA #1 (epoch 0, counter 0)
    pt_r1 = b"reply-protected-link-1"
    w_r1 = _seal_record(k_r2i, DIR_R2I, 0, 0, RECORD_DATA, pt_r1)
    assert _open_record(k_r2i, DIR_R2I, 0, 0, w_r1) == (RECORD_DATA, pt_r1)
    records.append(
        {
            "direction": "r_to_i",
            "kind": "data",
            "epoch": 0,
            "counter": 0,
            "payload": pt_r1.hex(),
            "wire": w_r1.hex(),
        }
    )

    # 3. I -> R DATA #2 (epoch 0, counter 1) triggers automatic REKEY (epoch 0, counter 2)
    pt2 = b"trigger-rekey-2"
    w2 = _seal_record(k_i2r, DIR_I2R, 0, 1, RECORD_DATA, pt2)
    assert _open_record(k_i2r, DIR_I2R, 0, 1, w2) == (RECORD_DATA, pt2)
    records.append(
        {
            "direction": "i_to_r",
            "kind": "data",
            "epoch": 0,
            "counter": 1,
            "payload": pt2.hex(),
            "wire": w2.hex(),
        }
    )

    w_rekey = _seal_record(k_i2r, DIR_I2R, 0, 2, RECORD_REKEY, b"")
    assert _open_record(k_i2r, DIR_I2R, 0, 2, w_rekey) == (RECORD_REKEY, b"")
    k_i2r_epoch1 = _rekey_step(k_i2r)
    records.append(
        {
            "direction": "i_to_r",
            "kind": "rekey",
            "epoch": 0,
            "counter": 2,
            "payload": "",
            "wire": w_rekey.hex(),
            "next_key": k_i2r_epoch1.hex(),
        }
    )

    # 4. I -> R DATA #3 (epoch 1, counter 0)
    pt3 = b"after-rekey-epoch-1"
    w3 = _seal_record(k_i2r_epoch1, DIR_I2R, 1, 0, RECORD_DATA, pt3)
    assert _open_record(k_i2r_epoch1, DIR_I2R, 1, 0, w3) == (RECORD_DATA, pt3)
    records.append(
        {
            "direction": "i_to_r",
            "kind": "data",
            "epoch": 1,
            "counter": 0,
            "payload": pt3.hex(),
            "wire": w3.hex(),
        }
    )

    # 5. I -> R CLOSE (epoch 1, counter 1)
    w_close = _seal_record(k_i2r_epoch1, DIR_I2R, 1, 1, RECORD_CLOSE, b"")
    assert len(w_close) == 19
    assert _open_record(k_i2r_epoch1, DIR_I2R, 1, 1, w_close) == (RECORD_CLOSE, b"")
    records.append(
        {
            "direction": "i_to_r",
            "kind": "close",
            "epoch": 1,
            "counter": 1,
            "payload": "",
            "wire": w_close.hex(),
        }
    )

    return {
        "name": name,
        "i_seed": i_seed.hex(),
        "r_seed": r_seed.hex(),
        "i_public": i_pub.hex(),
        "r_public": r_pub.hex(),
        "i_public_relay": i_public_relay,
        "r_public_relay": r_public_relay,
        "sk_i": sk_i.hex(),
        "sk_r": sk_r.hex(),
        "msg1": msg1.hex(),
        "msg2": msg2.hex(),
        "msg3": msg3.hex(),
        "h1": h1.hex(),
        "h2": h2.hex(),
        "h3": h3.hex(),
        "k_i2r": k_i2r.hex(),
        "k_r2i": k_r2i.hex(),
        "k_i2r_epoch1": k_i2r_epoch1.hex(),
        "rekey_after_records": 2,
        "records": records,
    }


def self_check():
    if not __debug__:
        raise SystemExit(
            "self-checks use assert and are disabled under python -O; refusing to continue"
        )
    id_self_check()
    ratchet_self_check()

    # RFC 8032 section 7.1 TEST 1 (empty message)
    s1 = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    pk1 = bytes.fromhex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
    sig1 = bytes.fromhex(
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
        "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    )
    assert ed25519_public(s1) == pk1
    assert ed25519_sign(s1, b"") == sig1
    assert ed25519_verify(pk1, b"", sig1)
    bad = bytearray(sig1)
    bad[0] ^= 1
    assert not ed25519_verify(pk1, b"", bytes(bad))

    # RFC 8032 section 7.1 TEST 2 (1-byte message 0x72)
    s2 = bytes.fromhex("4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb")
    pk2 = bytes.fromhex("3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c")
    sig2 = bytes.fromhex(
        "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da"
        "085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
    )
    assert ed25519_public(s2) == pk2
    assert ed25519_sign(s2, b"\x72") == sig2
    assert ed25519_verify(pk2, b"\x72", sig2)
    bad2 = bytearray(sig2)
    bad2[-1] ^= 0x80
    assert not ed25519_verify(pk2, b"\x72", bytes(bad2))


def generate_vectors():
    i_seed = bytes(range(32))
    r_seed = bytes.fromhex("00" * 31 + "ff")
    combos = [
        ("anon_anon", False, False, 1),
        ("anon_public", False, True, 2),
        ("public_anon", True, False, 3),
        ("public_public", True, True, 4),
    ]
    cases = []
    for name, i_rel, r_rel, tag in combos:
        sk_i = hashlib.sha256(f"pathweft/link-ref/sk-i/{tag}".encode("ascii")).digest()
        sk_r = hashlib.sha256(f"pathweft/link-ref/sk-r/{tag}".encode("ascii")).digest()
        cases.append(run_case(name, i_seed, r_seed, sk_i, sk_r, i_rel, r_rel))
    return {"version": 1, "cases": cases}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--write", type=pathlib.Path, help="Write vectors JSON to path")
    group.add_argument("--check", type=pathlib.Path, help="Check vectors JSON matches path")
    args = parser.parse_args()

    self_check()
    data = generate_vectors()
    rendered = json.dumps(data, indent=2) + "\n"

    if args.write is not None:
        args.write.parent.mkdir(parents=True, exist_ok=True)
        args.write.write_text(rendered, encoding="utf-8")
        print(f"Wrote {len(data['cases'])} Protected Links v1 vectors to {args.write}")
    elif args.check is not None:
        existing = args.check.read_text(encoding="utf-8")
        if existing != rendered:
            print(f"ERROR: vector mismatch in {args.check}", file=sys.stderr)
            return 1
        print(f"OK: {args.check} matches all {len(data['cases'])} reference vectors")
    else:
        sys.stdout.write(rendered)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
