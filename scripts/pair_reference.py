#!/usr/bin/env python3
"""Independent Python reference vectors for E-121 pairing (`NearbyInvite` and `PWP1`).

Standard library only. Reuses RFC-checked Identity v2 derivation from `identity_v2_reference.py`
and RFC 8032-checked Ed25519 signing/verification from `link_reference.py`.

Run: python3 scripts/pair_reference.py
"""
import base64
import hashlib
import hmac
import struct

from identity_v2_reference import identity, self_check as id_self_check
from link_reference import ed25519_sign, ed25519_verify, self_check as link_self_check

# NearbyInvite v1 constants
NEARBY_INVITE_PREFIX = "pathweft:contact-invite/1/"
NEARBY_INVITE_VERSION = 1
NEARBY_INVITE_DOMAIN = b"pathweft/contact-invite/v1"
MAX_NEARBY_INVITE_CHARS = 512

# PWP1 constants
PAIR_REQUEST_INNER_LEN = 768
PAIR_CHALLENGE_INNER_LEN = 192
PAIR_CONFIRM_INNER_LEN = 768
PAIR_ACK_INNER_LEN = 128

PAIR_REQ_TAG_DOMAIN = b"pathweft/pair-req-tag/v1\0"
PAIR_CHALLENGE_TAG_DOMAIN = b"pathweft/pair-challenge-tag/v1\0"
PAIR_CONFIRM_TAG_DOMAIN = b"pathweft/pair-confirm-tag/v1\0"
PAIR_ACK_TAG_DOMAIN = b"pathweft/pair-ack-tag/v1\0"

PAIR_REQ_HMAC_DOMAIN = b"pathweft/pair-req-hmac/v1\0"
PAIR_REQ_HASH_DOMAIN = b"pathweft/pair-req-hash/v1\0"
PAIR_MATCH_DOMAIN = b"pathweft/pair-match/v1\0"

PAIR_REQ_SIG_DOMAIN = b"pathweft/pair-req-sig/v1"
PAIR_CHALLENGE_SIG_DOMAIN = b"pathweft/pair-challenge-sig/v1"
PAIR_CONFIRM_SIG_DOMAIN = b"pathweft/pair-confirm-sig/v1"


def sha256(data):
    return hashlib.sha256(data).digest()


def hmac_sha256(key, data):
    return hmac.new(key, data, hashlib.sha256).digest()


def b64url_nopad(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def sign_domain(sign_seed, domain, message):
    return ed25519_sign(sign_seed, domain + b"\x00" + message)


def verify_domain(sign_pub, domain, message, sig):
    return ed25519_verify(sign_pub, domain + b"\x00" + message, sig)


def pad_to(data, size):
    assert len(data) <= size, f"inner payload too large: {len(data)} > {size}"
    return data + b"\x00" * (size - len(data))


def build_nearby_invite(b_sign_seed, b_pk, invite_id, created, expires, secret, name):
    assert len(b_pk) == 64
    assert len(invite_id) == 32
    assert len(secret) == 32 and secret != b"\x00" * 32
    if created == 0:
        assert expires == 0
    else:
        assert created < expires and expires - created <= 86400
    name_bytes = name.encode("utf-8")
    assert len(name_bytes) <= 32
    body = (
        bytes([NEARBY_INVITE_VERSION])
        + b_pk
        + invite_id
        + struct.pack(">QQ", created, expires)
        + secret
        + bytes([len(name_bytes)])
        + name_bytes
    )
    sig = sign_domain(b_sign_seed, NEARBY_INVITE_DOMAIN, body)
    assert verify_domain(b_pk[32:], NEARBY_INVITE_DOMAIN, body, sig)
    raw = body + sig
    text = NEARBY_INVITE_PREFIX + b64url_nopad(raw)
    assert len(text) <= MAX_NEARBY_INVITE_CHARS
    return raw, sig, text


def request_tag(invite_id, secret, link_binding):
    assert secret != b"\x00" * 32
    return sha256(PAIR_REQ_TAG_DOMAIN + invite_id + secret + link_binding)[:8]


def challenge_tag(invite_id, secret, nonce_a, link_binding):
    assert secret != b"\x00" * 32
    return sha256(PAIR_CHALLENGE_TAG_DOMAIN + invite_id + secret + nonce_a + link_binding)[:8]


def confirm_tag(invite_id, secret, nonce_a, link_binding):
    assert secret != b"\x00" * 32
    return sha256(PAIR_CONFIRM_TAG_DOMAIN + invite_id + secret + nonce_a + link_binding)[:8]


def ack_tag(invite_id, secret, nonce_a, nonce_b, link_binding):
    assert secret != b"\x00" * 32
    return sha256(PAIR_ACK_TAG_DOMAIN + invite_id + secret + nonce_a + nonce_b + link_binding)[:8]


def pair_req_hmac(secret, invite_id, b_pk, a_pk, nonce_a):
    assert secret != b"\x00" * 32
    return hmac_sha256(secret, PAIR_REQ_HMAC_DOMAIN + invite_id + b_pk + a_pk + nonce_a)


def pair_req_hash(inner_768):
    assert len(inner_768) == PAIR_REQUEST_INNER_LEN
    return sha256(PAIR_REQ_HASH_DOMAIN + inner_768)


def match_code(secret, invite_id, b_pk, a_pk, req_hash, nonce_b):
    assert secret != b"\x00" * 32
    m = hmac_sha256(secret, PAIR_MATCH_DOMAIN + invite_id + b_pk + a_pk + req_hash + nonce_b)
    return struct.unpack(">I", m[:4])[0] % 1_000_000


def build_pair_request(a_sign_seed, a_pk, b_pk, invite_id, secret, nonce_a, a_name, a_desc, link_binding):
    name_bytes = a_name.encode("utf-8")
    assert len(name_bytes) <= 32
    assert len(a_desc) <= 512
    qr_proof = pair_req_hmac(secret, invite_id, b_pk, a_pk, nonce_a)
    sig_input = (
        invite_id
        + b_pk
        + a_pk
        + nonce_a
        + qr_proof
        + bytes([len(name_bytes)])
        + name_bytes
        + sha256(a_desc)
        + link_binding
    )
    sig_a = sign_domain(a_sign_seed, PAIR_REQ_SIG_DOMAIN, sig_input)
    assert verify_domain(a_pk[32:], PAIR_REQ_SIG_DOMAIN, sig_input, sig_a)
    inner = pad_to(
        bytes([1])
        + invite_id
        + nonce_a
        + a_pk
        + bytes([len(name_bytes)])
        + name_bytes
        + struct.pack(">H", len(a_desc))
        + a_desc
        + qr_proof
        + sig_a,
        PAIR_REQUEST_INNER_LEN,
    )
    req_hash = pair_req_hash(inner)
    return qr_proof, sig_a, inner, req_hash


def build_pair_challenge(b_sign_seed, b_pk, a_pk, invite_id, req_hash, nonce_b):
    sig_input = invite_id + b_pk + a_pk + req_hash + nonce_b
    sig_b = sign_domain(b_sign_seed, PAIR_CHALLENGE_SIG_DOMAIN, sig_input)
    assert verify_domain(b_pk[32:], PAIR_CHALLENGE_SIG_DOMAIN, sig_input, sig_b)
    inner = pad_to(
        bytes([1]) + invite_id + req_hash + nonce_b + sig_b,
        PAIR_CHALLENGE_INNER_LEN,
    )
    return sig_b, inner


def build_pair_confirm(b_sign_seed, b_pk, a_pk, invite_id, req_hash, nonce_b, b_desc):
    assert len(b_desc) <= 512
    sig_input = invite_id + b_pk + a_pk + req_hash + nonce_b + sha256(b_desc)
    sig_b = sign_domain(b_sign_seed, PAIR_CONFIRM_SIG_DOMAIN, sig_input)
    assert verify_domain(b_pk[32:], PAIR_CONFIRM_SIG_DOMAIN, sig_input, sig_b)
    inner = pad_to(
        bytes([1])
        + invite_id
        + req_hash
        + nonce_b
        + struct.pack(">H", len(b_desc))
        + b_desc
        + sig_b,
        PAIR_CONFIRM_INNER_LEN,
    )
    return sig_b, inner


def build_pair_ack(invite_id, nonce_a, nonce_b):
    return pad_to(bytes([1]) + invite_id + nonce_a + nonce_b, PAIR_ACK_INNER_LEN)


def main():
    id_self_check()
    link_self_check()

    # Deterministic identities (A = Maya, B = Ravi)
    a_seed = bytes(range(32))
    b_seed = bytes.fromhex("00" * 31 + "ff")
    _, a_sign_seed, a_x_pub, a_s_pub, _ = identity(a_seed)
    _, b_sign_seed, b_x_pub, b_s_pub, _ = identity(b_seed)
    a_pk = a_x_pub + a_s_pub
    b_pk = b_x_pub + b_s_pub

    invite_id = bytes(range(0x10, 0x30))
    secret = bytes(range(0x40, 0x60))
    nonce_a = bytes(range(0x70, 0x80))
    nonce_b = bytes(range(0x90, 0xA0))
    link_binding_1 = bytes([0xA5] * 32)
    link_binding_2 = bytes([0x5A] * 32)

    created = 1_767_000_000
    expires = created + 900

    a_name = "Maya"
    b_name = "Ravi"
    a_desc = b"\x01desc-a-sample"
    b_desc = b"\x02desc-b-sample"

    # 1. NearbyInvite vectors (wall-clock and clockless)
    inv_raw, inv_sig, inv_text = build_nearby_invite(
        b_sign_seed, b_pk, invite_id, created, expires, secret, b_name
    )
    inv0_raw, inv0_sig, inv0_text = build_nearby_invite(
        b_sign_seed, b_pk, invite_id, 0, 0, secret, ""
    )

    print("=== NEARBY INVITE (CLOCK) ===")
    print(f"b_seed   = {b_seed.hex()}")
    print(f"b_pk     = {b_pk.hex()}")
    print(f"raw_len  = {len(inv_raw)}")
    print(f"raw      = {inv_raw.hex()}")
    print(f"sig      = {inv_sig.hex()}")
    print(f"text_len = {len(inv_text)}")
    print(f"text     = {inv_text}")

    print("=== NEARBY INVITE (CLOCKLESS) ===")
    print(f"raw_len  = {len(inv0_raw)}")
    print(f"raw      = {inv0_raw.hex()}")
    print(f"sig      = {inv0_sig.hex()}")
    print(f"text_len = {len(inv0_text)}")
    print(f"text     = {inv0_text}")

    # 2. Link-bound routing tags for two distinct link bindings
    print("=== ROUTING TAGS ===")
    for idx, lb in enumerate((link_binding_1, link_binding_2), start=1):
        rt = request_tag(invite_id, secret, lb)
        ct = challenge_tag(invite_id, secret, nonce_a, lb)
        ft = confirm_tag(invite_id, secret, nonce_a, lb)
        at = ack_tag(invite_id, secret, nonce_a, nonce_b, lb)
        print(f"lb{idx}            = {lb.hex()}")
        print(f"request_tag_{idx}  = {rt.hex()}")
        print(f"challenge_tag_{idx}= {ct.hex()}")
        print(f"confirm_tag_{idx}  = {ft.hex()}")
        print(f"ack_tag_{idx}      = {at.hex()}")

    # Sanity: tags differ across link bindings
    assert request_tag(invite_id, secret, link_binding_1) != request_tag(invite_id, secret, link_binding_2)
    assert challenge_tag(invite_id, secret, nonce_a, link_binding_1) != challenge_tag(invite_id, secret, nonce_a, link_binding_2)
    assert confirm_tag(invite_id, secret, nonce_a, link_binding_1) != confirm_tag(invite_id, secret, nonce_a, link_binding_2)
    assert ack_tag(invite_id, secret, nonce_a, nonce_b, link_binding_1) != ack_tag(invite_id, secret, nonce_a, nonce_b, link_binding_2)

    # 3. 4-step PWP1 inner frames + match code
    qr_proof, sig_a, req_inner, req_hash = build_pair_request(
        a_sign_seed, a_pk, b_pk, invite_id, secret, nonce_a, a_name, a_desc, link_binding_1
    )
    chal_sig_b, chal_inner = build_pair_challenge(
        b_sign_seed, b_pk, a_pk, invite_id, req_hash, nonce_b
    )
    code = match_code(secret, invite_id, b_pk, a_pk, req_hash, nonce_b)
    conf_sig_b, conf_inner = build_pair_confirm(
        b_sign_seed, b_pk, a_pk, invite_id, req_hash, nonce_b, b_desc
    )
    ack_inner = build_pair_ack(invite_id, nonce_a, nonce_b)

    print("=== PWP1 FRAMES ===")
    print(f"a_seed      = {a_seed.hex()}")
    print(f"a_pk        = {a_pk.hex()}")
    print(f"invite_id   = {invite_id.hex()}")
    print(f"secret      = {secret.hex()}")
    print(f"nonce_a     = {nonce_a.hex()}")
    print(f"nonce_b     = {nonce_b.hex()}")
    print(f"a_name      = {a_name}")
    print(f"a_desc      = {a_desc.hex()}")
    print(f"b_desc      = {b_desc.hex()}")
    print(f"qr_proof    = {qr_proof.hex()}")
    print(f"req_sig_a   = {sig_a.hex()}")
    print(f"req_hash    = {req_hash.hex()}")
    print(f"req_inner   = {req_inner.hex()}")
    print(f"chal_sig_b  = {chal_sig_b.hex()}")
    print(f"chal_inner  = {chal_inner.hex()}")
    print(f"match_code  = {code:06d}")
    print(f"conf_sig_b  = {conf_sig_b.hex()}")
    print(f"conf_inner  = {conf_inner.hex()}")
    print(f"ack_inner   = {ack_inner.hex()}")


if __name__ == "__main__":
    main()
