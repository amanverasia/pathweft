# Fuzzing

Coverage-guided fuzzing of the code that reads data from the network or from pasted text (security review, PENDING S-4). It uses [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) (libFuzzer) and needs a nightly toolchain. It is its own workspace, excluded from the main build.

| Target | What it feeds |
|---|---|
| `network_frame` | Bytes from a neighbour: `parse_network_frame`, then the envelope checks, or the discovery state machine on a known link and on a shared listener. |
| `payload` | A decrypted payload, a `Secure` header and ciphertext, a ratchet header (which must write back to the same bytes), and an inner message. |
| `ratchet_decrypt` | A forged ratchet message against a real session. Decrypt must refuse without panicking and must not change the session. |
| `link` | Protected Links `Msg 1`, `Msg 2` and `Msg 3`, and records on an established link. |
| `text_formats` | Invite, contact and feed cards (which must round-trip), and a signed feed post. |
| `mailbox_session` | A mailbox relay session, one message per line: account requests (`PMA1`: redeem, add, remove and list labels) from a client with no account, and deposit, pickup and save messages from the label owner, against a fresh relay store. |
| `mailbox_copy` | What a mailbox owner opens after picking up a copy: anyone can seal anything to the owner's mailbox key. |
| `routed_datagram` | A datagram on a discovered mailbox circuit. |
| `feed_request` | A feed request from a neighbour (`PWF1`: push a post, list, get) to a node that follows one feed. |

The last four reach the node's own handlers through `pathweft_node::fuzz_api`, a module compiled only under `cfg(fuzzing)` (cargo-fuzz sets it), so production builds do not contain it. Where a protocol authenticates the sender first, the input is what an attacker can send after authenticating with a key of its own.

Run from this folder:

```sh
RUSTFLAGS="--cfg fuzzing" cargo run --manifest-path seeds/Cargo.toml -- corpus   # valid examples to start from
cargo +nightly fuzz run -O -a network_frame corpus/network_frame -- -max_total_time=600 -max_len=32768
```

`-a` keeps debug assertions and integer-overflow checks on; with `-O` alone cargo-fuzz turns them off. The 23 Nov 2026 results are in [work/fuzzing-2026-11-23.md](../work/fuzzing-2026-11-23.md).

A crash is saved under `artifacts/<target>/`. Replay it with `cargo +nightly fuzz run <target> <file>`.

To check that the node's fuzz entry points still compile without nightly: `RUSTFLAGS="--cfg fuzzing" CARGO_TARGET_DIR=target/fuzzcheck cargo check -p pathweft-node` from the repository root.
