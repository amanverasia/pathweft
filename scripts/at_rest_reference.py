#!/usr/bin/env python3
"""Independent reference for the at-rest storage key and blob format (slice 1 of the node
integration, docs/forward-secrecy-spec.md "Saved messages").

Standard library only. The XChaCha20-Poly1305 and HKDF code is imported unchanged from the
independently verified scripts/ratchet_reference.py, whose self-checks run first.

  key  = HKDF-SHA256(salt = 32 zero bytes, ikm = identity seed, info = "pathweft/at-rest/v1", 32)
  blob = 0x01 || nonce(24) || XChaCha20-Poly1305(key, nonce, aad = label, plaintext)

Usage: python3 scripts/at_rest_reference.py   (prints the values the Rust known-answer test uses)
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ratchet_reference as rr  # noqa: E402

INFO = b"pathweft/at-rest/v1"
VERSION = b"\x01"


def at_rest_key(seed):
    return rr.hkdf(b"\x00" * 32, seed, INFO, 32)


def seal(seed, label, plaintext, nonce):
    assert len(nonce) == 24
    return VERSION + nonce + rr.xchacha20poly1305_encrypt(at_rest_key(seed), nonce, label, plaintext)


def main():
    rr.self_check()
    seed = bytes(range(32))
    nonce = bytes(range(0x40, 0x58))
    label = b"inbox/message-1"
    plaintext = b'{"kind":"text","text":"hello at rest"}'
    blob = seal(seed, label, plaintext, nonce)
    # Round trip through the reference decryptor as a self-check.
    opened = rr.xchacha20poly1305_decrypt(at_rest_key(seed), blob[1:25], label, blob[25:])
    assert opened == plaintext
    print("SEED       ", seed.hex())
    print("KEY        ", at_rest_key(seed).hex())
    print("NONCE      ", nonce.hex())
    print("LABEL      ", label.decode())
    print("PLAINTEXT  ", plaintext.decode())
    print("BLOB       ", blob.hex())
    empty = seal(seed, b"", b"", nonce)
    print("EMPTY_BLOB ", empty.hex())


if __name__ == "__main__":
    main()
