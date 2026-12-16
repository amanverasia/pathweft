#!/usr/bin/env python3
"""Generate docs/forward-secrecy-transcript-input.json: the shared input for cross-checking two
independent implementations of the ratchet in docs/forward-secrecy-spec.md. Deterministic: every
secret is SHA-256 of a label. Operations are numbered by their position in "ops".

Format of the input (also see the spec's "Cross-check transcript"):
  scenarios: [{name, use_hello}]            (run the whole ops list once per scenario)
  ad_a, ad_b: 64-byte hex identities (AD = ad_a || ad_b)
  alice: {ik_sec, ek_sec, dh_sec}   (identity X25519 secret, first-flight ephemeral secret, initial ratchet secret)
  bob:   {ik_sec, hk_sec}           (identity X25519 secret, hello secret)
  hello_id: u64
  restarts[k]: {alice:{ek_sec,dh_sec}, bob:{hk_sec}, hello_id}   (fresh secrets for a new session)
  ops[i]: {"op":"restart","index":k}   discard BOTH sessions and begin a new conversation k: Alice is created
          at once from restarts[k] (same long-term identities); Bob has NO session until a first delivery
          to him AUTHENTICATES (a failed first delivery leaves him without a session, and the next delivery
          to him is again treated as a first flight)
          {"op":"encrypt","who":"alice"|"bob","plaintext_hex":...}
          {"op":"deliver","to":"alice"|"bob","msg":j,"tamper":null|"ciphertext_last_byte"|"header_n_plus_1"}
  fresh_secrets[i]: hex32 supplied to operation i (used only by a deliver that performs a DH step)
Output of an implementation (one list per scenario): entry i = for encrypt {"header_hex","ciphertext_hex"}
or {"error":name}; for deliver {"ok":true,"plaintext_hex"} or {"ok":false,"error":name}."""
import hashlib, json, sys

def h32(label): return hashlib.sha256(label.encode()).hexdigest()
def h64(label): return hashlib.sha512(label.encode()).hexdigest()

ops = []
def enc(who, text): ops.append({"op": "encrypt", "who": who, "plaintext_hex": text.encode().hex()}); return len(ops) - 1
def dlv(to, msg, tamper=None): ops.append({"op": "deliver", "to": to, "msg": msg, "tamper": tamper}); return len(ops) - 1

a1 = enc("alice", "hello bob 1")
a2 = enc("alice", "hello bob 2")
a3 = enc("alice", "hello bob 3")
dlv("bob", a1)                     # first flight: bob derives SK, DH ratchet
dlv("bob", a3)                     # skips a2
b1 = enc("bob", "reply 1")
dlv("bob", a2)                     # uses the skipped key
dlv("alice", b1)                   # alice DH ratchet; init cleared
a4 = enc("alice", "after reply 1")
b2 = enc("bob", "reply 2")
b3 = enc("bob", "reply 3")
dlv("alice", b3)                   # skips b2
dlv("alice", b2)
dlv("bob", a4)                     # bob DH ratchet
dlv("bob", a4)                     # duplicate: key already used -> auth
a5 = enc("alice", "tamper target")
dlv("bob", a5, "ciphertext_last_byte")   # auth, state unchanged
dlv("bob", a5, "header_n_plus_1")        # auth (header is in the associated data)
dlv("bob", a5)                           # still decrypts
# a burst with loss and reordering
burst = [enc("bob", f"burst {i}") for i in range(12)]
dlv("alice", burst[11])
for i in (3, 0, 7, 1):
    dlv("alice", burst[i])
a6 = enc("alice", "alice speaks again")
dlv("bob", a6)
b4 = enc("bob", "bob answers")
dlv("alice", b4)
dlv("alice", burst[3])             # already used -> auth
# a long run to hit the skip limit (MAX_SKIP = 1000)
long_run = [enc("alice", f"long {i}") for i in range(1003)]
dlv("bob", long_run[1002])         # gap of 1002 > MAX_SKIP -> skip_limit
dlv("bob", long_run[1000])         # gap of 1000 is allowed: stores 1000 skipped keys
dlv("bob", long_run[0])            # first of the run, from the skipped store
dlv("bob", long_run[1002])         # now only 1 skip: ok
b5 = enc("bob", "final reply")
dlv("alice", b5)

# ---- conversation 2: first flight arrives out of order (message 2 first, then 0 and 1)
ops.append({"op": "restart", "index": 0})
c0 = enc("alice", "restart-1 msg 0")
c1 = enc("alice", "restart-1 msg 1")
c2 = enc("alice", "restart-1 msg 2")
dlv("bob", c2)
dlv("bob", c0)
dlv("bob", c1)
cb = enc("bob", "restart-1 reply")
dlv("alice", cb)

# ---- conversation 3: the first delivery fails authentication, then the real one succeeds
ops.append({"op": "restart", "index": 1})
d0 = enc("alice", "restart-2 msg 0")
d1 = enc("alice", "restart-2 msg 1")
dlv("bob", d0, "ciphertext_last_byte")   # fails: Bob must still have no session
dlv("bob", d1)                           # first flight (n = 1) succeeds
dlv("bob", d0)                           # the untampered first message, from the skipped store

# ---- conversation 4: more than MAX_STORED_SKIPPED (2000) skipped keys, so the oldest are evicted
ops.append({"op": "restart", "index": 2})
big = [enc("alice", f"big {i}") for i in range(3003)]
dlv("bob", big[1000])      # skips 0..999 (1000 stored)
dlv("bob", big[2001])      # skips 1001..2000 (2000 stored in total)
dlv("bob", big[3002])      # skips 2002..3001 (3000 would be stored: the oldest 1000 are evicted)
dlv("bob", big[5])         # evicted -> auth
dlv("bob", big[1500])      # kept -> ok
dlv("bob", big[1000 + 1])  # kept -> ok  (index 1001 was stored in the second jump)
dlv("bob", big[2500])      # kept -> ok

doc = {
    "version": 1,
    "scenarios": [{"name": "hello", "use_hello": True}, {"name": "fallback", "use_hello": False}],
    "ad_a": h64("pathweft-transcript/identity-a"),
    "ad_b": h64("pathweft-transcript/identity-b"),
    "alice": {"ik_sec": h32("pathweft-transcript/alice/ik"), "ek_sec": h32("pathweft-transcript/alice/ek"),
              "dh_sec": h32("pathweft-transcript/alice/dh")},
    "bob": {"ik_sec": h32("pathweft-transcript/bob/ik"), "hk_sec": h32("pathweft-transcript/bob/hk")},
    "hello_id": 7,
    "restarts": [
        {"alice": {"ek_sec": h32(f"pathweft-transcript/restart{k}/alice/ek"), "dh_sec": h32(f"pathweft-transcript/restart{k}/alice/dh")},
         "bob": {"hk_sec": h32(f"pathweft-transcript/restart{k}/bob/hk")}, "hello_id": 100 + k}
        for k in range(3)],
    "ops": ops,
    "fresh_secrets": [h32(f"pathweft-transcript/fresh/{i}") for i in range(len(ops))],
}
out = sys.argv[1] if len(sys.argv) > 1 else "docs/forward-secrecy-transcript-input.json"
with open(out, "w") as f:
    json.dump(doc, f, indent=1)
    f.write("\n")
print(f"wrote {out}: {len(ops)} operations")
