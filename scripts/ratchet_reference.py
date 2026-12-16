#!/usr/bin/env python3
"""Independent Python reference implementation of the Pathweft ratchet.

Written from docs/forward-secrecy-spec.md ("Primitives" and "Ratchet algorithm (byte-exact ...)"
and "Cross-check transcript") only. Standard library only. The X25519 ladder follows RFC 7748
section 5; HKDF follows RFC 5869; XChaCha20-Poly1305-IETF (HChaCha20, ChaCha20, Poly1305) is
written here by hand.

Usage: python3 scripts/ratchet_reference.py INPUT.json OUTPUT.json

Self-checks run first and the script refuses to continue if any fails.
"""
import copy
import hashlib
import hmac
import json
import struct
import sys

# =================================================================================================
# Primitives
# =================================================================================================

ZERO32 = b"\x00" * 32


def hkdf(salt, ikm, info, n):
    """HKDF-SHA256 (RFC 5869). An empty salt means 32 zero bytes (as in the spec); HMAC pads a
    short key with zeros, so empty and 32 zero bytes give the same PRK."""
    if len(salt) == 0:
        salt = ZERO32
    prk = hmac.new(salt, ikm, hashlib.sha256).digest()
    out, block, i = b"", b"", 1
    while len(out) < n:
        block = hmac.new(prk, block + info + bytes([i]), hashlib.sha256).digest()
        out += block
        i += 1
    return out[:n]


def hmac_sha256(key, data):
    return hmac.new(key, data, hashlib.sha256).digest()


# ---- X25519 (RFC 7748 section 5) ------------------------------------------------------------
_P = 2**255 - 19
_A24 = 121665
BASE_POINT = (9).to_bytes(32, "little")


def x25519(k, u):
    k = bytearray(k)
    k[0] &= 248
    k[31] &= 127
    k[31] |= 64
    kn = int.from_bytes(k, "little")
    x1 = int.from_bytes(u, "little") & ((1 << 255) - 1)
    x2, z2, x3, z3, swap = 1, 0, x1, 1, 0
    for t in reversed(range(255)):
        kt = (kn >> t) & 1
        swap ^= kt
        if swap:
            x2, x3, z2, z3 = x3, x2, z3, z2
        swap = kt
        a = (x2 + z2) % _P
        aa = a * a % _P
        b = (x2 - z2) % _P
        bb = b * b % _P
        e = (aa - bb) % _P
        c = (x3 + z3) % _P
        d = (x3 - z3) % _P
        da = d * a % _P
        cb = c * b % _P
        x3 = (da + cb) ** 2 % _P
        z3 = x1 * (da - cb) ** 2 % _P
        x2 = aa * bb % _P
        z2 = e * (aa + _A24 * e) % _P
    if swap:
        x2, x3, z2, z3 = x3, x2, z3, z2
    return (x2 * pow(z2, _P - 2, _P) % _P).to_bytes(32, "little")


def x25519_public(secret):
    return x25519(secret, BASE_POINT)


# ---- ChaCha20 / HChaCha20 / Poly1305 / XChaCha20-Poly1305-IETF --------------------------------
_M32 = 0xFFFFFFFF
_SIGMA = (0x61707865, 0x3320646E, 0x79622D32, 0x6B206574)


def _rotl(v, c):
    return ((v << c) & _M32) | (v >> (32 - c))


def _qr(s, a, b, c, d):
    s[a] = (s[a] + s[b]) & _M32
    s[d] = _rotl(s[d] ^ s[a], 16)
    s[c] = (s[c] + s[d]) & _M32
    s[b] = _rotl(s[b] ^ s[c], 12)
    s[a] = (s[a] + s[b]) & _M32
    s[d] = _rotl(s[d] ^ s[a], 8)
    s[c] = (s[c] + s[d]) & _M32
    s[b] = _rotl(s[b] ^ s[c], 7)


def _rounds(s):
    for _ in range(10):
        _qr(s, 0, 4, 8, 12)
        _qr(s, 1, 5, 9, 13)
        _qr(s, 2, 6, 10, 14)
        _qr(s, 3, 7, 11, 15)
        _qr(s, 0, 5, 10, 15)
        _qr(s, 1, 6, 11, 12)
        _qr(s, 2, 7, 8, 13)
        _qr(s, 3, 4, 9, 14)


def chacha20_block(key, counter, nonce12):
    init = list(_SIGMA) + list(struct.unpack("<8I", key)) + [counter & _M32] + list(struct.unpack("<3I", nonce12))
    s = list(init)
    _rounds(s)
    return struct.pack("<16I", *[(s[i] + init[i]) & _M32 for i in range(16)])


def chacha20_xor(key, counter, nonce12, data):
    out = bytearray()
    for i in range(0, len(data), 64):
        ks = chacha20_block(key, counter + i // 64, nonce12)
        chunk = data[i:i + 64]
        out += bytes(a ^ b for a, b in zip(chunk, ks))
    return bytes(out)


def hchacha20(key, nonce16):
    s = list(_SIGMA) + list(struct.unpack("<8I", key)) + list(struct.unpack("<4I", nonce16))
    _rounds(s)
    return struct.pack("<8I", *(s[0:4] + s[12:16]))


def poly1305(key, msg):
    r = int.from_bytes(key[:16], "little") & 0x0FFFFFFC0FFFFFFC0FFFFFFC0FFFFFFF
    s = int.from_bytes(key[16:32], "little")
    p = (1 << 130) - 5
    acc = 0
    for i in range(0, len(msg), 16):
        block = msg[i:i + 16]
        n = int.from_bytes(block + b"\x01", "little")
        acc = (acc + n) * r % p
    return ((acc + s) & ((1 << 128) - 1)).to_bytes(16, "little")


def _pad16(b):
    return b"\x00" * ((16 - len(b) % 16) % 16)


def _aead_mac_data(aad, ct):
    return aad + _pad16(aad) + ct + _pad16(ct) + struct.pack("<QQ", len(aad), len(ct))


def chacha20poly1305_encrypt(key, nonce12, aad, plaintext):
    otk = chacha20_block(key, 0, nonce12)[:32]
    ct = chacha20_xor(key, 1, nonce12, plaintext)
    return ct + poly1305(otk, _aead_mac_data(aad, ct))


def chacha20poly1305_decrypt(key, nonce12, aad, ct_and_tag):
    """Returns plaintext, or None when the tag does not verify."""
    if len(ct_and_tag) < 16:
        return None
    ct, tag = ct_and_tag[:-16], ct_and_tag[-16:]
    otk = chacha20_block(key, 0, nonce12)[:32]
    if not hmac.compare_digest(poly1305(otk, _aead_mac_data(aad, ct)), tag):
        return None
    return chacha20_xor(key, 1, nonce12, ct)


def xchacha20poly1305_encrypt(key, nonce24, aad, plaintext):
    subkey = hchacha20(key, nonce24[:16])
    return chacha20poly1305_encrypt(subkey, b"\x00\x00\x00\x00" + nonce24[16:], aad, plaintext)


def xchacha20poly1305_decrypt(key, nonce24, aad, ct_and_tag):
    subkey = hchacha20(key, nonce24[:16])
    return chacha20poly1305_decrypt(subkey, b"\x00\x00\x00\x00" + nonce24[16:], aad, ct_and_tag)


# =================================================================================================
# Self-checks (run before anything else)
# =================================================================================================

def _hx(s):
    return bytes.fromhex("".join(s.split()))


def self_check():
    if not __debug__:
        raise SystemExit("self-checks use assert and are disabled under python -O; refusing to continue")
    # --- HKDF-SHA256, RFC 5869 test case 1 and 3
    okm1 = hkdf(_hx("000102030405060708090a0b0c"), _hx("0b" * 22), _hx("f0f1f2f3f4f5f6f7f8f9"), 42)
    assert okm1 == _hx("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf"
                       "34007208d5b887185865"), "HKDF RFC 5869 case 1"
    okm3 = hkdf(b"", _hx("0b" * 22), b"", 42)
    assert okm3 == _hx("8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d"
                       "9d201395faa4b61a96c8"), "HKDF RFC 5869 case 3"
    # --- HMAC-SHA256, RFC 4231 test case 1 (stdlib hmac)
    assert hmac_sha256(_hx("0b" * 20), b"Hi There") == _hx(
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"), "HMAC RFC 4231 case 1"
    # --- X25519, RFC 7748 section 5.2 (both vectors) and 6.1
    assert x25519(_hx("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4"),
                  _hx("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c")) == _hx(
        "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552"), "X25519 5.2 #1"
    assert x25519(_hx("4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d"),
                  _hx("e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493")) == _hx(
        "95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957"), "X25519 5.2 #2"
    a = _hx("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
    b = _hx("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")
    ka = x25519_public(a)
    kb = x25519_public(b)
    assert ka == _hx("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"), "X25519 6.1 A pub"
    assert kb == _hx("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f"), "X25519 6.1 B pub"
    k = _hx("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742")
    assert x25519(a, kb) == k and x25519(b, ka) == k, "X25519 6.1 shared"
    # --- ChaCha20-Poly1305 RFC 8439 section 2.8.2
    pt = _hx("4c616469657320616e642047656e746c656d656e206f662074686520636c6173"
             "73206f66202739393a204966204920636f756c64206f6666657220796f75206f"
             "6e6c79206f6e652074697020666f7220746865206675747572652c2073756e73"
             "637265656e20776f756c642062652069742e")
    aad = _hx("50515253c0c1c2c3c4c5c6c7")
    key = _hx("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f")
    n12 = _hx("070000004041424344454647")
    assert chacha20_block(key, 0, n12)[:32] == _hx(
        "7bac2b252db447af09b67a55a4e955840ae1d6731075d9eb2a9375783ed553ff"), "RFC 8439 poly key"
    ct8439 = _hx("d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6"
                 "3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36"
                 "92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc"
                 "3ff4def08e4b7a9de576d26586cec64b6116")
    tag8439 = _hx("1ae10b594f09e26a7e902ecbd0600691")
    assert chacha20poly1305_encrypt(key, n12, aad, pt) == ct8439 + tag8439, "RFC 8439 2.8.2 encrypt"
    assert chacha20poly1305_decrypt(key, n12, aad, ct8439 + tag8439) == pt, "RFC 8439 2.8.2 decrypt"
    bad = bytearray(ct8439 + tag8439)
    bad[-1] ^= 1
    assert chacha20poly1305_decrypt(key, n12, aad, bytes(bad)) is None, "RFC 8439 corrupted tag accepted"
    # --- XChaCha20-Poly1305, draft-irtf-cfrg-xchacha-03 A.3.1
    nx = _hx("404142434445464748494a4b4c4d4e4f5051525354555657")
    ctx = _hx("bd6d179d3e83d43b9576579493c0e939572a1700252bfaccbed2902c21396cbb"
              "731c7f1b0b4aa6440bf3a82f4eda7e39ae64c6708c54c216cb96b72e1213b452"
              "2f8c9ba40db5d945b11b69b982c1bb9e3f3fac2bc369488f76b2383565d3fff9"
              "21f9664c97637da9768812f615c68b13b52e")
    tagx = _hx("c0875924c1c7987947deafd8780acf49")
    assert xchacha20poly1305_encrypt(key, nx, aad, pt) == ctx + tagx, "XChaCha A.3.1 encrypt"
    assert xchacha20poly1305_decrypt(key, nx, aad, ctx + tagx) == pt, "XChaCha A.3.1 decrypt"
    # corrupted tag, corrupted ciphertext, corrupted AAD must all be rejected
    for mutate in range(3):
        c, t, ad = bytearray(ctx), bytearray(tagx), bytearray(aad)
        if mutate == 0:
            t[0] ^= 0x80
        elif mutate == 1:
            c[5] ^= 1
        else:
            ad[0] ^= 1
        assert xchacha20poly1305_decrypt(key, nx, bytes(ad), bytes(c) + bytes(t)) is None, \
            "XChaCha corrupted input accepted (%d)" % mutate
    # a short input (shorter than a tag) must be rejected, not crash
    assert xchacha20poly1305_decrypt(key, nx, aad, b"\x00" * 15) is None
    return ["HKDF-SHA256 RFC 5869 case 1: OK", "HKDF-SHA256 RFC 5869 case 3: OK",
            "HMAC-SHA256 RFC 4231 case 1: OK",
            "X25519 RFC 7748 5.2 (2 vectors) and 6.1 (pubs + shared): OK",
            "ChaCha20-Poly1305 RFC 8439 2.8.2 (poly key, encrypt, decrypt, corrupted tag rejected): OK",
            "XChaCha20-Poly1305 draft-xchacha-03 A.3.1 (encrypt, decrypt, corrupted tag/ct/aad rejected): OK"]


# =================================================================================================
# Ratchet (spec: "Ratchet algorithm (byte-exact ...)")
# =================================================================================================

MAX_SKIP = 1000
MAX_STORED_SKIPPED = 2000
U32 = 0xFFFFFFFF
U64 = 0xFFFFFFFFFFFFFFFF
ROOT_INFO = b"pathweft/ratchet/root/v1"
MSG_INFO = b"pathweft/ratchet/msg/v1"
INIT_INFO = b"pathweft/ratchet/init/v1"


class RatchetError(Exception):
    def __init__(self, name):
        super().__init__(name)
        self.name = name


def dh(sk, pk):
    out = x25519(sk, pk)
    if out == ZERO32:
        raise RatchetError("malformed")  # all-zero DH result: "DH failure" is listed under malformed
    return out


def kdf_rk(rk, dh_out):
    out = hkdf(rk, dh_out, ROOT_INFO, 64)
    return out[:32], out[32:64]


def kdf_ck(ck):
    return hmac_sha256(ck, b"\x01"), hmac_sha256(ck, b"\x02")  # (message_key, next_chain_key)


def msg_keys(mk):
    okm = hkdf(ZERO32, mk, MSG_INFO, 56)
    return okm[:32], okm[32:56]


def header_bytes(h):
    """h: dict(ratchet_pub, pn, n, init) with init None or (ek_pub, hello_id|None)."""
    out = h["ratchet_pub"] + struct.pack(">II", h["pn"], h["n"])
    if h["init"] is None:
        return out + b"\x00"
    ek_pub, hello_id = h["init"]
    out += b"\x01" + ek_pub
    if hello_id is None:
        return out + b"\x00"
    return out + b"\x01" + struct.pack(">Q", hello_id)


def parse_header(b):
    """Exact inverse of header_bytes; anything else is malformed."""
    if len(b) < 41:
        raise RatchetError("malformed")
    ratchet_pub = bytes(b[:32])
    pn, n = struct.unpack(">II", b[32:40])
    flag = b[40]
    pos = 41
    if flag == 0:
        init = None
    elif flag == 1:
        if len(b) < pos + 33:
            raise RatchetError("malformed")
        ek_pub = bytes(b[pos:pos + 32])
        hflag = b[pos + 32]
        pos += 33
        if hflag == 0:
            hello_id = None
        elif hflag == 1:
            if len(b) < pos + 8:
                raise RatchetError("malformed")
            hello_id = struct.unpack(">Q", b[pos:pos + 8])[0]
            pos += 8
        else:
            raise RatchetError("malformed")
        init = (ek_pub, hello_id)
    else:
        raise RatchetError("malformed")
    if pos != len(b):
        raise RatchetError("malformed")
    return {"ratchet_pub": ratchet_pub, "pn": pn, "n": n, "init": init}


def aead_encrypt(mk, ad, header, plaintext):
    key, nonce = msg_keys(mk)
    return xchacha20poly1305_encrypt(key, nonce, ad + header_bytes(header), plaintext)


def aead_decrypt(mk, ad, header, ciphertext):
    key, nonce = msg_keys(mk)
    pt = xchacha20poly1305_decrypt(key, nonce, ad + header_bytes(header), ciphertext)
    if pt is None:
        raise RatchetError("auth")
    return pt


class State:
    """DHs=(sec,pub), DHr=pub|None, RK, CKs|None, CKr|None, Ns, Nr, PN, AD,
    skipped = list (oldest first) of (dh_pub, n, message_key), init = (ek_pub, hello_id|None)|None."""

    def __init__(self):
        self.DHs = None
        self.DHr = None
        self.RK = None
        self.CKs = None
        self.CKr = None
        self.Ns = 0
        self.Nr = 0
        self.PN = 0
        self.AD = None
        self.skipped = []
        self.init = None
        self.confirmed_flag = False


def keypair(secret):
    return (bytes(secret), x25519_public(secret))


def init_alice(sk, ad, bob_ratchet_pub, fresh_secret, init):
    s = State()
    s.AD = ad
    s.DHs = keypair(fresh_secret)
    s.DHr = bob_ratchet_pub
    s.RK, s.CKs = kdf_rk(sk, dh(s.DHs[0], s.DHr))
    s.CKr = None
    s.Ns = s.Nr = s.PN = 0
    s.init = init
    s.skipped = []
    return s


def init_bob(sk, ad, bob_ratchet_keypair):
    s = State()
    s.AD = ad
    s.DHs = bob_ratchet_keypair
    s.DHr = None
    s.RK = sk
    s.CKs = s.CKr = None
    s.Ns = s.Nr = s.PN = 0
    s.init = None
    s.skipped = []
    return s


def encrypt(state, plaintext):
    """Returns (new_state, header_dict, ciphertext). Raises RatchetError('no_chain') or 'malformed'."""
    if state.CKs is None:
        raise RatchetError("no_chain")
    if state.Ns >= U32:
        raise RatchetError("malformed")  # Ns + 1 would overflow u32
    s = copy.deepcopy(state)
    mk, s.CKs = kdf_ck(s.CKs)
    header = {"ratchet_pub": s.DHs[1], "pn": s.PN, "n": s.Ns, "init": s.init}
    ct = aead_encrypt(mk, s.AD, header, plaintext)
    s.Ns += 1
    return s, header, ct


def _skip(s, until):
    if until > s.Nr and until - s.Nr > MAX_SKIP:
        raise RatchetError("skip_limit")
    if s.CKr is None and until > 0:
        raise RatchetError("malformed")
    while s.Nr < until:
        mk, s.CKr = kdf_ck(s.CKr)
        s.skipped.append((s.DHr, s.Nr, mk))
        if s.Nr >= U32:
            raise RatchetError("malformed")
        s.Nr += 1
    while len(s.skipped) > MAX_STORED_SKIPPED:
        s.skipped.pop(0)


def _dh_ratchet(s, new_dhr, fresh_secret):
    s.PN = s.Ns
    s.Ns = 0
    s.Nr = 0
    s.DHr = new_dhr
    s.RK, s.CKr = kdf_rk(s.RK, dh(s.DHs[0], s.DHr))
    s.DHs = keypair(fresh_secret)
    s.RK, s.CKs = kdf_rk(s.RK, dh(s.DHs[0], s.DHr))


def decrypt(state, header, ciphertext, fresh_secret):
    """Works on a copy. Returns (new_state, plaintext) or raises RatchetError (no state)."""
    s = copy.deepcopy(state)
    hit = None
    for idx, (dpub, n, mk) in enumerate(s.skipped):
        if dpub == header["ratchet_pub"] and n == header["n"]:
            hit = idx
            break
    if hit is not None:
        mk = s.skipped[hit][2]
        del s.skipped[hit]
        pt = aead_decrypt(mk, s.AD, header, ciphertext)
    else:
        if s.DHr is None or header["ratchet_pub"] != s.DHr:
            if s.CKr is not None:
                _skip(s, header["pn"])
            had_sent = s.Ns > 0  # Ns before the DH step
            _dh_ratchet(s, header["ratchet_pub"], fresh_secret)
            if had_sent:
                s.confirmed_flag = True
        _skip(s, header["n"])
        if s.CKr is None:
            raise RatchetError("malformed")  # no receiving chain to derive from (spec silent)
        mk, s.CKr = kdf_ck(s.CKr)
        if s.Nr >= U32:
            raise RatchetError("malformed")
        s.Nr += 1
        pt = aead_decrypt(mk, s.AD, header, ciphertext)
    if s.init is not None:
        s.init = None
    return s, pt


def confirmed(state):
    """True once a decrypt that performed a DH ratchet step succeeded while Ns > 0 before the step
    (the peer has answered our fresh ratchet key). Sticky; a failed decrypt never sets it because
    decrypt works on a copy."""
    return state.confirmed_flag


# ---- first-flight SK -------------------------------------------------------------------------
F32 = b"\xff" * 32


def sk_initiator(ik_a_sec, ek_a_sec, ik_b_pub, hk_b_pub):
    if hk_b_pub is not None:
        ikm = F32 + dh(ik_a_sec, hk_b_pub) + dh(ek_a_sec, ik_b_pub) + dh(ek_a_sec, hk_b_pub)
    else:
        ikm = F32 + dh(ik_a_sec, ik_b_pub) + dh(ek_a_sec, ik_b_pub)
    return hkdf(ZERO32, ikm, INIT_INFO, 32)


def sk_responder(ik_b_sec, hk_b_sec, ik_a_pub, ek_a_pub):
    if hk_b_sec is not None:
        ikm = F32 + dh(hk_b_sec, ik_a_pub) + dh(ik_b_sec, ek_a_pub) + dh(hk_b_sec, ek_a_pub)
    else:
        ikm = F32 + dh(ik_b_sec, ik_a_pub) + dh(ik_b_sec, ek_a_pub)
    return hkdf(ZERO32, ikm, INIT_INFO, 32)


def accept_first_flight(ad, ik_b_sec, hk_b_sec, hello_id_known, ik_a_pub, header, ciphertext, fresh_secret):
    """Responder side of the first flight: derive SK from the header's init block, InitBob, then
    Decrypt on that fresh state (decrypt works on a copy). Returns (state, plaintext) only if the
    first message authenticates; otherwise raises RatchetError and no session exists.
    The responder's secrets are inputs: hk_b_sec is used when the header names a hello id."""
    if header["init"] is None:
        raise RatchetError("malformed")
    ek_pub, h_id = header["init"]
    if h_id is not None:
        if h_id != hello_id_known:
            raise RatchetError("malformed")
        sk = sk_responder(ik_b_sec, hk_b_sec, ik_a_pub, ek_pub)
        kp = (hk_b_sec, x25519_public(hk_b_sec))
    else:
        sk = sk_responder(ik_b_sec, None, ik_a_pub, ek_pub)
        kp = (ik_b_sec, x25519_public(ik_b_sec))
    return decrypt(init_bob(sk, ad, kp), header, ciphertext, fresh_secret)


# =================================================================================================
# Transcript runner
# =================================================================================================

def run_scenario(doc, use_hello):
    ad = bytes.fromhex(doc["ad_a"]) + bytes.fromhex(doc["ad_b"])
    a_ik_sec = bytes.fromhex(doc["alice"]["ik_sec"])
    b_ik_sec = bytes.fromhex(doc["bob"]["ik_sec"])
    a_ik_pub = x25519_public(a_ik_sec)
    b_ik_pub = x25519_public(b_ik_sec)

    def new_conversation(ek_sec_hex, dh_sec_hex, hk_sec_hex, hello_id):
        """Alice is created at once; Bob has no session until a first delivery authenticates."""
        ek_sec = bytes.fromhex(ek_sec_hex)
        dh_sec = bytes.fromhex(dh_sec_hex)
        hk_sec = bytes.fromhex(hk_sec_hex)
        ek_pub = x25519_public(ek_sec)
        hk_pub = x25519_public(hk_sec)
        if use_hello:
            sk = sk_initiator(a_ik_sec, ek_sec, b_ik_pub, hk_pub)
            bob_ratchet_pub = hk_pub
            init = (ek_pub, hello_id)
        else:
            sk = sk_initiator(a_ik_sec, ek_sec, b_ik_pub, None)
            bob_ratchet_pub = b_ik_pub
            init = (ek_pub, None)
        sess = {"alice": init_alice(sk, ad, bob_ratchet_pub, dh_sec, init), "bob": None}
        return sess, hk_sec, hello_id

    sessions, b_hk_sec, hello_id = new_conversation(
        doc["alice"]["ek_sec"], doc["alice"]["dh_sec"], doc["bob"]["hk_sec"], doc["hello_id"])

    results = []      # entry per op
    messages = {}     # op index -> (header dict, ciphertext) for encrypt ops that succeeded

    for i, op in enumerate(doc["ops"]):
        if op["op"] == "restart":
            k = op["index"]
            r = doc["restarts"][k]
            sessions, b_hk_sec, hello_id = new_conversation(
                r["alice"]["ek_sec"], r["alice"]["dh_sec"], r["bob"]["hk_sec"], r["hello_id"])
            results.append({"restart": k})
        elif op["op"] == "encrypt":
            who = op["who"]
            st = sessions[who]
            try:
                if st is None:
                    raise RatchetError("no_chain")
                new, header, ct = encrypt(st, bytes.fromhex(op["plaintext_hex"]))
                sessions[who] = new
                messages[i] = (header, ct)
                results.append({"header_hex": header_bytes(header).hex(), "ciphertext_hex": ct.hex()})
            except RatchetError as e:
                results.append({"error": e.name})
        elif op["op"] == "deliver":
            to = op["to"]
            fresh = bytes.fromhex(doc["fresh_secrets"][i])
            if op["msg"] not in messages:
                results.append({"ok": False, "error": "malformed"})
                continue
            header, ct = messages[op["msg"]]
            tamper = op.get("tamper")
            if tamper == "ciphertext_last_byte":
                ct = ct[:-1] + bytes([ct[-1] ^ 1])
            elif tamper == "header_n_plus_1":
                header = dict(header)
                header["n"] = header["n"] + 1
            # the wire form of the header is HEADER_BYTES; go through it so parsing is exercised
            try:
                if header["n"] > U32:
                    raise RatchetError("malformed")
                header = parse_header(header_bytes(header))
                st = sessions[to]
                if st is None:
                    # No session: this delivery is a first flight. A session exists only if it
                    # authenticates; a failure leaves the side without a session.
                    if to == "bob":
                        new, pt = accept_first_flight(ad, b_ik_sec, b_hk_sec, hello_id, a_ik_pub,
                                                      header, ct, fresh)
                    else:
                        raise RatchetError("malformed")  # Alice always has a session in this transcript
                else:
                    new, pt = decrypt(st, header, ct, fresh)
                sessions[to] = new
                results.append({"ok": True, "plaintext_hex": pt.hex()})
            except RatchetError as e:
                results.append({"ok": False, "error": e.name})
        else:
            raise ValueError("unknown op %r" % op["op"])
    return results


def main(argv):
    for line in self_check():
        print("self-check:", line, file=sys.stderr)
    if len(argv) != 3:
        print("usage: ratchet_reference.py INPUT.json OUTPUT.json", file=sys.stderr)
        return 2
    with open(argv[1]) as f:
        doc = json.load(f)
    if doc.get("version") != 1:
        print("unsupported input version", file=sys.stderr)
        return 2
    out = {"version": 1, "scenarios": {}}
    for sc in doc["scenarios"]:
        out["scenarios"][sc["name"]] = run_scenario(doc, sc["use_hello"])
    with open(argv[2], "w") as f:
        json.dump(out, f, sort_keys=True, indent=1)
        f.write("\n")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv))
    except AssertionError as e:
        print("SELF-CHECK FAILED:", e, file=sys.stderr)
        sys.exit(1)
