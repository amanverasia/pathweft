#!/usr/bin/env python3
"""Reference values for Pathweft identity v2 (docs/identity-v2-spec.md), computed with the Python
standard library only: HKDF-SHA256 (RFC 5869), X25519 (RFC 7748) and the Ed25519 public key from a
seed (RFC 8032). The script checks itself against the RFC test vectors before printing anything.
Run: python3 scripts/identity_v2_reference.py [seed_hex]"""
import hashlib, hmac, sys

# ---- HKDF-SHA256 (RFC 5869) -------------------------------------------------------------------
def hkdf(ikm, info, length=32, salt=b"\x00" * 32):
    prk = hmac.new(salt, ikm, hashlib.sha256).digest()
    out, block, i = b"", b"", 1
    while len(out) < length:
        block = hmac.new(prk, block + info + bytes([i]), hashlib.sha256).digest()
        out += block
        i += 1
    return out[:length]

# ---- X25519 (RFC 7748 section 5) ---------------------------------------------------------------
P = 2**255 - 19
A24 = 121665

def x25519(k, u):
    k = bytearray(k)
    k[0] &= 248; k[31] &= 127; k[31] |= 64
    kn = int.from_bytes(k, "little")
    x1 = int.from_bytes(u, "little") & ((1 << 255) - 1)
    x2, z2, x3, z3, swap = 1, 0, x1, 1, 0
    for t in reversed(range(255)):
        kt = (kn >> t) & 1
        swap ^= kt
        if swap: x2, x3, z2, z3 = x3, x2, z3, z2
        swap = kt
        a = (x2 + z2) % P; aa = a * a % P
        b = (x2 - z2) % P; bb = b * b % P
        e = (aa - bb) % P
        c = (x3 + z3) % P; d = (x3 - z3) % P
        da = d * a % P; cb = c * b % P
        x3 = (da + cb) ** 2 % P
        z3 = x1 * (da - cb) ** 2 % P
        x2 = aa * bb % P
        z2 = e * (aa + A24 * e) % P
    if swap: x2, x3, z2, z3 = x3, x2, z3, z2
    return (x2 * pow(z2, P - 2, P) % P).to_bytes(32, "little")

BASE = (9).to_bytes(32, "little")

# ---- Ed25519 public key from seed (RFC 8032 section 5.1.5) --------------------------------------
Q = 2**255 - 19
D = -121665 * pow(121666, Q - 2, Q) % Q
GY = 4 * pow(5, Q - 2, Q) % Q
def _recover_x(y, sign):
    x2 = (y * y - 1) * pow(D * y * y + 1, Q - 2, Q) % Q
    x = pow(x2, (Q + 3) // 8, Q)
    if (x * x - x2) % Q: x = x * pow(2, (Q - 1) // 4, Q) % Q
    if x & 1 != sign: x = Q - x
    return x
GX = _recover_x(GY, 0)
G = (GX, GY, 1, GX * GY % Q)

def _add(p, q):
    a = (p[1] - p[0]) * (q[1] - q[0]) % Q
    b = (p[1] + p[0]) * (q[1] + q[0]) % Q
    c = 2 * p[3] * q[3] * D % Q
    d = 2 * p[2] * q[2] % Q
    e, f, g, h = b - a, d - c, d + c, b + a
    return (e * f % Q, g * h % Q, f * g % Q, e * h % Q)

def _mul(s, p):
    r = (0, 1, 1, 0)
    while s:
        if s & 1: r = _add(r, p)
        p = _add(p, p)
        s >>= 1
    return r

def ed25519_public(seed):
    h = bytearray(hashlib.sha512(seed).digest()[:32])
    h[0] &= 248; h[31] &= 127; h[31] |= 64
    x, y, z, _ = _mul(int.from_bytes(h, "little"), G)
    zi = pow(z, Q - 2, Q)
    x, y = x * zi % Q, y * zi % Q
    return (y | ((x & 1) << 255)).to_bytes(32, "little")

# ---- self checks against the RFC vectors ---------------------------------------------------------
def self_check():
    # RFC 7748 section 5.2, first X25519 vector
    k = bytes.fromhex("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4")
    u = bytes.fromhex("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c")
    assert x25519(k, u).hex() == "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552"
    # RFC 7748 section 6.1 Alice public key
    a = bytes.fromhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
    assert x25519(a, BASE).hex() == "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"
    # RFC 8032 section 7.1 TEST 1 public key
    s = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    assert ed25519_public(s).hex() == "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
    # RFC 5869 test case 1
    ikm = bytes.fromhex("0b" * 22)
    salt = bytes.fromhex("000102030405060708090a0b0c")
    info = bytes.fromhex("f0f1f2f3f4f5f6f7f8f9")
    assert hkdf(ikm, info, 42, salt).hex() == "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"

def identity(seed):
    x_secret = hkdf(seed, b"pathweft/identity/x25519/v2")
    sign_seed = hkdf(seed, b"pathweft/identity/ed25519/v2")
    x_pub = x25519(x_secret, BASE)
    s_pub = ed25519_public(sign_seed)
    public = x_pub + s_pub
    node_id = hashlib.sha256(b"pathweft/node-id/v2\0" + public).digest()
    return x_secret, sign_seed, x_pub, s_pub, node_id

if __name__ == "__main__":
    self_check()
    seed = bytes.fromhex(sys.argv[1]) if len(sys.argv) > 1 else bytes(range(32))
    xs, ss, xp, sp, nid = identity(seed)
    print("seed         ", seed.hex())
    print("x25519 secret", xs.hex())
    print("ed25519 seed ", ss.hex())
    print("x25519 public", xp.hex())
    print("ed25519 pub  ", sp.hex())
    print("public (128) ", (xp + sp).hex())
    print("node id      ", nid.hex())
