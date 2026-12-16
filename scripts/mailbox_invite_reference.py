#!/usr/bin/env python3
"""Reference values for Pathweft mailbox invite cards and secret hashes (docs/mailbox-invites-spec.md).

Uses only the Python standard library and verifies identity_v2_reference.py's RFC self-checks
before computing invite cards and SHA-256 secret hashes.
Run: python3 scripts/mailbox_invite_reference.py
"""
import hashlib
import ipaddress

from identity_v2_reference import identity, self_check

CARD_PREFIX = "pathweft:mailbox-invite/1/"
CARD_DOMAIN = b"pathweft/mailbox-invite-card/v1\0"
SECRET_DOMAIN = b"pathweft/mailbox-invite/secret/v1\0"
MAX_INVITE_CARD_CHARS = 264


def canonical_addr(text):
    if text is None:
        return None
    if text.startswith("["):
        host, sep, port_s = text[1:].partition("]:")
        assert sep == "]:", f"invalid bracketed socket addr: {text!r}"
        ip = ipaddress.IPv6Address(host)
        assert not ip.is_unspecified, "unspecified IPv6"
        rendered = f"[{ip.compressed}]:{int(port_s)}"
    else:
        host, sep, port_s = text.rpartition(":")
        assert sep == ":", f"invalid IPv4 socket addr: {text!r}"
        ip = ipaddress.IPv4Address(host)
        assert not ip.is_unspecified, "unspecified IPv4"
        rendered = f"{ip.compressed}:{int(port_s)}"
    port = int(port_s)
    assert 1 <= port <= 65535
    assert rendered == text, f"non-canonical socket addr: {text!r} != {rendered!r}"
    return rendered


def invite_card(relay_public_64, secret_16, addr=None):
    assert len(relay_public_64) == 64 and len(secret_16) == 16
    assert secret_16 != b"\x00" * 16
    addr_c = canonical_addr(addr)
    addr_bytes = addr_c.encode("ascii") if addr_c is not None else b""
    digest = hashlib.sha256(CARD_DOMAIN + relay_public_64 + secret_16 + addr_bytes).digest()
    checksum = digest[:2].hex()
    card = f"{CARD_PREFIX}{relay_public_64.hex()}/{secret_16.hex()}/{checksum}"
    if addr_c is not None:
        card += f"/{addr_c}"
    assert len(card) <= MAX_INVITE_CARD_CHARS
    return card


def secret_hash(relay_node_id_32, secret_16):
    assert len(relay_node_id_32) == 32 and len(secret_16) == 16
    return hashlib.sha256(SECRET_DOMAIN + relay_node_id_32 + secret_16).digest()


def main():
    self_check()
    _, _, xp_seq, sp_seq, nid_seq = identity(bytes.fromhex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"))
    _, _, xp_ff, sp_ff, nid_ff = identity(bytes.fromhex("00" * 31 + "ff"))
    pub_seq = xp_seq + sp_seq
    pub_ff = xp_ff + sp_ff

    sec_a = bytes.fromhex("00112233445566778899aabbccddeeff")
    sec_b = bytes.fromhex("ffeeddccbbaa99887766554433221100")

    vectors = [
        ("bare", pub_seq, nid_seq, sec_a, None),
        ("ipv4", pub_seq, nid_seq, sec_a, "192.168.1.20:39001"),
        ("ipv6_compressed", pub_ff, nid_ff, sec_b, "[2001:db8::1]:39001"),
        ("ipv6_max", pub_ff, nid_ff, sec_b, "[ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff]:65535"),
    ]
    for label, pub, nid, sec, addr in vectors:
        card = invite_card(pub, sec, addr)
        shash = secret_hash(nid, sec).hex()
        print(f"[{label}] len={len(card)}")
        print(f"  relay_public = {pub.hex()}")
        print(f"  relay_id     = {nid.hex()}")
        print(f"  secret       = {sec.hex()}")
        print(f"  addr         = {addr}")
        print(f"  card         = {card}")
        print(f"  secret_hash  = {shash}")


if __name__ == "__main__":
    main()
