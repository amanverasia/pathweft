#!/usr/bin/env python3
"""Generate docs/group-messages-transcript-input.json, the shared input for cross-checking two independent
implementations of signed group messages and retracts (docs/group-messages-spec.md section 11 item 8).
Deterministic: identities come from labelled SHA-256 seeds, salts and fake ids from labelled hashes, and Ed25519
signatures are deterministic. No randomness, no clocks.

Run: python3 scripts/group_message_transcript_inputs.py [OUTPUT_PATH]
     python3 scripts/group_message_transcript_inputs.py --check     # the committed input must equal a fresh run

The layout of the input and of the output is described at the top of scripts/group_message_reference.py.
Identities: seed = SHA-256(b"pathweft/group-message-transcript/identity/" + label). The seed IS written to the file
(unlike the membership transcript) so that a second implementation can also ENCODE and SIGN: the seeds are
throw-away test values. identity v2 derives the keys from the seed (hkdf "pathweft/identity/x25519/v2" and
"pathweft/identity/ed25519/v2").

Scenario kinds: encoding | malformed | authority | retract | order | blocked | watermark | gaps | serve | plan
Every step may carry "expect" (a subset of the reference's step result) used only by the reference's self-test.
"""
import hashlib, json, os, sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import group_membership_reference as GM  # noqa: E402
import group_message_reference as R  # noqa: E402

PREFIX = b"pathweft/group-message-transcript/"
CHANNEL = b"org.example.chat"
ZERO32 = bytes(32)

_IDS = {}


def seed_of(label):
    return hashlib.sha256(PREFIX + b"identity/" + label.encode()).digest()


def ID(label):
    if label not in _IDS:
        _IDS[label] = GM.Identity(seed_of(label))
    return _IDS[label]


def fake(label, n=32):
    return hashlib.sha256(PREFIX + b"fake/" + label.encode()).digest()[:n]


class S:
    """Scenario builder."""

    def __init__(self, name, kind, note):
        self.name, self.kind, self.note = name, kind, note
        self.wires, self.order = {}, []          # membership event name -> wire; creation order
        self.e = {}                              # name -> event id
        self.gid = None
        self.steps, self.items = [], {}
        self.receiver, self.blocked, self.deferred = None, [], set()
        self.expect_final = None

    # ---- membership ---------------------------------------------------------------------------
    def _ev(self, name, wire):
        assert name not in self.e, name
        self.wires[name] = wire
        self.order.append(name)
        self.e[name] = GM.event_id_of(wire[:-64])
        return self.e[name]

    def create(self, name, by):
        ident = ID(by)
        w = GM.build_wire(ident, GM.CREATE, ZERO32, [], name=b"Test group", channel=CHANNEL,
                          creator_identity=ident.public,
                          nonce=hashlib.sha256(PREFIX + b"nonce/" + self.name.encode()).digest()[:16])
        self.gid = self._ev(name, w)

    def _p(self, parents):
        return [self.e[p] for p in parents]

    def add(self, name, by, parents, who):
        self._ev(name, GM.build_wire(ID(by), GM.ADD, self.gid, self._p(parents), identity=ID(who).public,
                                     replaces=ZERO32, label=b""))

    def rem(self, name, by, parents, who):
        self._ev(name, GM.build_wire(ID(by), GM.REMOVE, self.gid, self._p(parents), target=ID(who).node_id))

    def pro(self, name, by, parents, who):
        self._ev(name, GM.build_wire(ID(by), GM.PROMOTE, self.gid, self._p(parents), target=ID(who).node_id))

    def dem(self, name, by, parents, who):
        self._ev(name, GM.build_wire(ID(by), GM.DEMOTE, self.gid, self._p(parents), target=ID(who).node_id))

    def lea(self, name, by, parents):
        self._ev(name, GM.build_wire(ID(by), GM.LEAVE, self.gid, self._p(parents)))

    def defer(self, *names):
        """These membership events are not held at the start (they arrive with add_membership, or never)."""
        self.deferred.update(names)

    def tips(self, *names):
        return sorted(self.e[n][:8] for n in names)

    def tips_hex(self, *names):
        return [t.hex() for t in self.tips(*names)]

    def nid(self, label):
        return ID(label).node_id

    # ---- messages ---------------------------------------------------------------------------
    def _fp(self, x):
        return self.items[x][1].fp if isinstance(x, str) else x

    def _seen(self, seen):
        return sorted(self._fp(x) for x in seen)

    def salt(self, name):
        return hashlib.sha256(PREFIX + b"salt/" + self.name.encode() + b"/" + name.encode()).digest()[:16]

    def msg(self, name, by, seq, tips, text="hello", seen=(), salt=None):
        t = text if isinstance(text, bytes) else text.encode()
        w = R.build_message(ID(by), self.gid, seq, self._seen(seen), self.tips(*tips) if tips and isinstance(tips[0], str) else tips,
                            salt or self.salt(name), t)
        self.items[name] = (w, R.decode(w))
        return w

    def retr(self, name, by, seq, tips, target, seen=()):
        tg = self.items[target][1].msg_id if isinstance(target, str) else target
        w = R.build_retract(ID(by), self.gid, seq, self._seen(seen), self.tips(*tips) if tips and isinstance(tips[0], str) else tips, tg)
        self.items[name] = (w, R.decode(w))
        return w

    def build(self, name, by, kind, seq, tips, seen=(), text="hello", target=None, salt=None, expect=None):
        """Like msg/retr but also emits a 'build' step (the second implementation must reproduce the bytes)."""
        if kind == "message":
            self.msg(name, by, seq, tips, text, seen, salt)
            st = {"op": "build", "name": name, "signer": by, "kind": kind, "seq": seq,
                  "seen": [f.hex() for f in self._seen(seen)], "log_tips": [t.hex() for t in self._tipbytes(tips)],
                  "salt": (salt or self.salt(name)).hex(), "text_hex": (text if isinstance(text, bytes) else text.encode()).hex()}
        else:
            self.retr(name, by, seq, tips, target, seen)
            st = {"op": "build", "name": name, "signer": by, "kind": kind, "seq": seq,
                  "seen": [f.hex() for f in self._seen(seen)], "log_tips": [t.hex() for t in self._tipbytes(tips)],
                  "target": (self.items[target][1].msg_id if isinstance(target, str) else target).hex()}
        if expect:
            st["expect"] = expect
        self.steps.append(st)

    def _tipbytes(self, tips):
        return self.tips(*tips) if tips and isinstance(tips[0], str) else tips

    # ---- steps ------------------------------------------------------------------------------------
    def st(self, op, expect=None, **kw):
        d = {"op": op}
        d.update(kw)
        if expect:
            d["expect"] = expect
        self.steps.append(d)

    def _w(self, x, key="wire"):
        if isinstance(x, bytes):
            return {key: x.hex()}
        return {key: self.items[x][0].hex()}

    def recv(self, x, expect=None):
        self.st("receive", expect, **self._w(x))

    def recv_stub(self, stub, retract, expect=None):
        stub_hex = self.items[stub][1].stub_bytes().hex() if isinstance(stub, str) else stub.hex()
        self.st("receive_stub", expect, stub=stub_hex, **self._w(retract, "retract"))

    def decode(self, x, expect=None, form="wire", ident=None, group=True):
        kw = self._w(x)
        kw["form"] = form
        if group:
            kw["expected_group"] = self.gid.hex()
        if ident:
            kw["public_identity"] = ID(ident).public.hex()
        self.st("decode", expect, **kw)

    def mid(self, name):
        return self.items[name][1].msg_id.hex()

    def fp(self, name):
        return self.items[name][1].fp.hex()

    def final(self, **named):
        """Expect the final state of named items (by their msg_id), see the self-test of the reference."""
        self.expect_final = self.expect_final or {}
        for n, exp in named.items():
            self.expect_final.setdefault("record", {})[self.mid(n)] = exp

    def final_raw(self, **kw):
        self.expect_final = self.expect_final or {}
        self.expect_final.update(kw)

    def json(self):
        mem = [self.wires[n].hex() for n in self.order if n not in self.deferred]
        d = {"name": self.name, "kind": self.kind, "note": self.note, "group_id": self.gid.hex(),
             "membership": mem, "steps": self.steps}
        if self.receiver:
            d["receiver"] = ID(self.receiver).node_id.hex()
        if self.blocked:
            d["blocked"] = sorted(ID(b).node_id.hex() for b in self.blocked)
        if self.expect_final:
            d["expect_final"] = self.expect_final
        return d

    def late(self, *names):
        return {"events": [self.wires[n].hex() for n in names]}


def X(**kw):
    return kw


# ---- standard groups -------------------------------------------------------------------------------------------
def base(s):
    """A admin; B, C, D members. View tip for senders: addD."""
    s.create("create", "A")
    s.add("addB", "A", ["create"], "B")
    s.add("addC", "A", ["addB"], "C")
    s.add("addD", "A", ["addC"], "D")


def base_admins(s):
    """A and C admins; B, D members. View tip: addD."""
    s.create("create", "A")
    s.add("addB", "A", ["create"], "B")
    s.add("addC", "A", ["addB"], "C")
    s.pro("proC", "A", ["addC"], "C")
    s.add("addD", "A", ["proC"], "D")


T = ["addD"]


# ---- raw (possibly malformed) items ------------------------------------------------------------------------------
def raw(s, by, *, version=R.VERSION, kind=1, group=None, author=None, seq=1, seen=(), tips=None, n_seen=None, n_tips=None,
        body=None, salt=None, text=b"hello", text_len=None, trailer=b"", cut=None, sign=True, flip_sig=False,
        signer=None, commit=None):
    tips = s.tips(*T) if tips is None else tips
    salt = salt if salt is not None else fake("rawsalt" + by, 16)
    if body is None:
        body = (commit if commit is not None else R.text_commit_of(salt, text)) if kind == 1 else fake("rawtarget", 32)
    M = (bytes([version, kind]) + (group if group is not None else s.gid) + (author if author is not None else ID(by).node_id)
         + seq.to_bytes(8, "big") + (1).to_bytes(8, "big") + bytes([len(seen) if n_seen is None else n_seen]) + b"".join(seen)
         + bytes([len(tips) if n_tips is None else n_tips]) + b"".join(tips) + body)
    sig = (signer and ID(signer) or ID(by)).sign(R.DOMAIN_SIG, M) if sign else bytes(64)
    if flip_sig:
        sig = sig[:10] + bytes([sig[10] ^ 1]) + sig[11:]
    w = M + sig
    if kind == 1:
        w += salt + (len(text) if text_len is None else text_len).to_bytes(2, "big") + text
    w += trailer
    return w[:cut] if cut is not None else w


def seen_n(n):
    return sorted(fake("seen%d" % i, 16) for i in range(n))


# ==============================================================================================================
# encoding scenarios
# ==============================================================================================================
def sc_encoding():
    out = []
    s = S("message-minimal", "encoding", "A one-tip, no-seen message from a member; build, decode, receive.")
    base(s)
    s.build("m1", "B", "message", 1, T, expect={"wire_len": 211})
    s.decode("m1", {"verdict": "decoded", "signature_valid": True}, ident="B")
    s.recv("m1", {"verdict": "accepted", "state": "visible", "receipt": True})
    out.append(s)

    s = S("message-four-seen", "encoding", "Four seen fingerprints (the maximum); the cited messages are unknown, so four gaps remain.")
    base(s)
    s.build("m1", "B", "message", 1, T, seen=seen_n(4), expect={"wire_len": 275})
    s.recv("m1", {"verdict": "accepted", "state": "visible"})
    s.st("gap_report", {"cited": [{"state": "unresolved_gap"}] * 4})
    out.append(s)

    s = S("message-multibyte-utf8", "encoding", "Text with 2-, 3- and 4-byte UTF-8 characters.")
    base(s)
    s.build("m1", "C", "message", 1, T, text="héllo 世界 \U0001F600")
    s.recv("m1", {"verdict": "accepted", "state": "visible"})
    out.append(s)

    s = S("message-text-512-ascii", "encoding", "Exactly 512 bytes of ASCII text: the maximum.")
    base(s)
    s.build("m1", "B", "message", 1, T, text="0123456789abcdef" * 32, expect={"text_len": 512})
    s.recv("m1", {"verdict": "accepted", "state": "visible"})
    out.append(s)

    s = S("message-text-512-two-byte", "encoding", "Exactly 512 bytes made of 256 two-byte characters.")
    base(s)
    s.build("m1", "B", "message", 1, T, text="é" * 256, expect={"text_len": 512})
    s.recv("m1", {"verdict": "accepted", "state": "visible"})
    out.append(s)

    s = S("message-maximum-size-838", "encoding",
          "Eight log tips, four seen, 512-byte text: the largest message, 838 bytes (spec section 2 budget).")
    s.create("create", "A")
    names = []
    for i in range(1, 9):
        s.add("c%d" % i, "A", ["create"], "X%d" % i)
        names.append("c%d" % i)
    s.build("m1", "A", "message", 1, names, seen=seen_n(4), text="0123456789abcdef" * 32,
            expect={"wire_len": 838, "text_len": 512})
    s.recv("m1", {"verdict": "accepted", "state": "visible"})
    out.append(s)

    s = S("retract-maximum-size-308", "encoding", "Eight log tips, four seen: the largest retract and stub, 308 bytes; an admin may retract an unseen target.")
    s.create("create", "A")
    names = []
    for i in range(1, 9):
        s.add("c%d" % i, "A", ["create"], "X%d" % i)
        names.append("c%d" % i)
    s.build("r1", "A", "retract", 1, names, seen=seen_n(4), target=fake("t1"), expect={"wire_len": 308})
    s.recv("r1", {"verdict": "accepted", "state": "retract_early"})
    out.append(s)

    s = S("retract-minimal", "encoding", "A retract by the author of the message; build, decode, receive both.")
    base(s)
    s.build("m1", "B", "message", 1, T)
    s.build("r1", "B", "retract", 2, T, seen=["m1"], target="m1")
    s.decode("r1", {"verdict": "decoded", "kind": "retract", "signature_valid": True}, ident="B")
    s.recv("m1", {"state": "visible"})
    s.recv("r1", {"verdict": "accepted", "state": "retract_applied",
                  "events": [{"type": "group_msg_retracted", "by": ID("B").node_id.hex(), "by_admin": False}]})
    out.append(s)

    s = S("stub-decodes-only-as-stub", "encoding", "The text-free stub (M || signature) decodes in stub form only.")
    base(s)
    s.build("m1", "B", "message", 1, T)
    stub = s.items["m1"][1].stub_bytes()
    s.decode(stub, {"verdict": "decoded", "kind": "message"}, form="stub", ident="B")
    s.decode(stub, {"verdict": "malformed", "reason": "bad_length"}, form="wire")
    s.recv(stub, {"verdict": "malformed", "reason": "bad_length"})
    out.append(s)
    return out


# ==============================================================================================================
# strict decoding: one scenario per rule
# ==============================================================================================================
def sc_malformed():
    out = []

    def one(name, reason, mk, form="wire", note=None, group_ok=True):
        s = S("malformed-" + name, "malformed", note or "Strict decoding: %s." % reason)
        base(s)
        w = mk(s)
        s.decode(w, {"verdict": "malformed", "reason": reason}, form=form, ident="B", group=group_ok)
        if form == "wire":
            s.recv(w, {"verdict": "malformed", "reason": reason, "receipt": False})
        out.append(s)

    good = lambda s: raw(s, "B")                                  # a valid message wire built by hand
    one("too-short", "too_short", lambda s: good(s)[:82])
    one("version", "bad_version", lambda s: raw(s, "B", version=3))
    one("kind-0", "bad_kind", lambda s: raw(s, "B", kind=0))
    one("kind-3", "bad_kind", lambda s: raw(s, "B", kind=3))
    one("group-zero", "zero_group_id", lambda s: raw(s, "B", group=ZERO32))
    one("author-zero", "zero_author", lambda s: raw(s, "B", author=ZERO32))
    one("wrong-group", "wrong_group", lambda s: raw(s, "B", group=fake("othergroup")))
    one("seq-zero", "zero_seq", lambda s: raw(s, "B", seq=0))
    one("seen-5", "too_many_seen", lambda s: raw(s, "B", seen=seen_n(5)))
    one("seen-unsorted", "seen_unsorted", lambda s: raw(s, "B", seen=list(reversed(seen_n(2)))))
    one("seen-duplicate", "seen_unsorted", lambda s: raw(s, "B", seen=[seen_n(1)[0]] * 2))
    one("seen-truncated", "bad_length", lambda s: raw(s, "B", seen=seen_n(1), n_seen=2, cut=83 + 16))
    one("tips-0", "bad_log_tips_count", lambda s: raw(s, "B", tips=[], n_tips=0))
    one("tips-9", "bad_log_tips_count", lambda s: raw(s, "B", tips=sorted(fake("tip%d" % i, 8) for i in range(9))))
    one("tips-unsorted", "log_tips_unsorted", lambda s: raw(s, "B", tips=list(reversed(sorted(fake("tip%d" % i, 8) for i in range(2))))))
    one("tips-duplicate", "log_tips_unsorted", lambda s: raw(s, "B", tips=[fake("tip", 8)] * 2))
    one("tips-truncated", "bad_length", lambda s: raw(s, "B", tips=[fake("tipx", 8)], n_tips=2, cut=83 + 1 + 8))
    one("body-truncated", "bad_length", lambda s: raw(s, "B", cut=83 + 1 + 8 + 20))
    one("signature-truncated", "bad_length", lambda s: raw(s, "B", cut=83 + 1 + 8 + 32 + 30))
    one("salt-truncated", "bad_length", lambda s: raw(s, "B", cut=83 + 1 + 8 + 32 + 64 + 10))
    one("text-empty", "empty_text", lambda s: raw(s, "B", text=b"", text_len=0))
    one("text-513", "text_too_long", lambda s: raw(s, "B", text=b"a" * 513))
    one("text-shorter-than-length", "bad_length", lambda s: raw(s, "B", text=b"hello", text_len=9))
    one("trailing-byte", "trailing_bytes", lambda s: raw(s, "B", trailer=b"\x00"))
    one("utf8-invalid-byte", "bad_utf8", lambda s: raw(s, "B", text=b"ab\xffcd"))
    one("utf8-truncated-character", "bad_utf8", lambda s: raw(s, "B", text=b"ab\xc3"))
    one("utf8-overlong", "bad_utf8", lambda s: raw(s, "B", text=b"\xc0\x80"))
    one("utf8-surrogate", "bad_utf8", lambda s: raw(s, "B", text=b"\xed\xa0\x80"))
    one("text-contains-nul", "nul_in_text", lambda s: raw(s, "B", text=b"ab\x00cd"))
    one("commit-wrong-text", "text_commit_mismatch",
        lambda s: raw(s, "B", text=b"hello", commit=R.text_commit_of(fake("rawsaltB", 16), b"hellp")))
    one("commit-wrong-salt", "text_commit_mismatch",
        lambda s: raw(s, "B", text=b"hello", commit=R.text_commit_of(fake("othersalt", 16), b"hello")))
    one("retract-target-zero", "zero_target", lambda s: raw(s, "B", kind=2, body=ZERO32))
    one("retract-trailing-byte", "trailing_bytes", lambda s: raw(s, "B", kind=2, trailer=b"\x00"))
    one("retract-signature-truncated", "bad_length", lambda s: raw(s, "B", kind=2, cut=83 + 1 + 8 + 32 + 63))
    one("retract-with-message-trailer", "trailing_bytes",
        lambda s: raw(s, "B", kind=2) + fake("x", 16) + (5).to_bytes(2, "big") + b"hello")
    one("stub-trailing-byte", "trailing_bytes", lambda s: raw(s, "B", cut=83 + 1 + 8 + 32 + 64) + b"\x00", form="stub")
    one("stub-truncated", "bad_length", lambda s: raw(s, "B", cut=83 + 1 + 8 + 32 + 40), form="stub")
    one("stub-is-retract", "stub_not_message", lambda s: raw(s, "B", kind=2), form="stub")

    # a wrong signature decodes cleanly; the Ed25519 check fails (decode step) and the store invalidates it (receive step)
    s = S("wrong-signature", "malformed", "One flipped signature bit: decoding succeeds, Ed25519 verification fails, the store says invalid/bad_signature.")
    base(s)
    w = raw(s, "B", flip_sig=True)
    s.decode(w, {"verdict": "decoded", "signature_valid": False}, ident="B")
    s.recv(w, {"verdict": "invalid", "reason": "bad_signature", "receipt": False, "held": False})
    out.append(s)

    s = S("wrong-signing-key", "malformed", "Signed by C but claiming B as the author: bad_signature.")
    base(s)
    w = raw(s, "B", signer="C")
    s.decode(w, {"verdict": "decoded", "signature_valid": False}, ident="B")
    s.recv(w, {"verdict": "invalid", "reason": "bad_signature"})
    out.append(s)
    return out


# ==============================================================================================================
# authority at the cited membership view (GM-R9)
# ==============================================================================================================
def sc_authority():
    out = []

    s = S("author-member-valid", "authority", "A current member's message is accepted; the app is told once.")
    base(s)
    s.msg("m1", "C", 1, T)
    s.recv("m1", {"verdict": "accepted", "state": "visible", "events": [{"type": "group_msg_received"}]})
    out.append(s)

    s = S("author-never-added", "authority", "The author's identity appears nowhere in the cited view.")
    base(s)
    s.msg("m1", "Z", 1, T)
    s.recv("m1", {"verdict": "invalid", "reason": "author_unknown", "receipt": False, "held": False})
    out.append(s)

    s = S("author-added-after-cited-view", "authority", "C cites a view from before C was added: C's identity is not in that view.")
    base(s)
    s.msg("m1", "C", 1, ["addB"])
    s.recv("m1", {"verdict": "invalid", "reason": "author_unknown"})
    out.append(s)

    s = S("author-removed-view-after-removal", "authority", "B cites a view that already contains B's removal.")
    base(s)
    s.rem("remB", "A", T, "B")
    s.msg("m1", "B", 1, ["remB"])
    s.recv("m1", {"verdict": "invalid", "reason": "author_not_member"})
    out.append(s)

    s = S("author-removed-later-valid-at-cited-view", "authority",
          "B was removed later, but B's message cites a view in which B is a member: still valid (offline catch-up).")
    base(s)
    s.rem("remB", "A", T, "B")
    s.msg("m1", "B", 1, T)
    s.recv("m1", {"verdict": "accepted", "state": "visible"})
    out.append(s)

    s = S("author-left-view-after-leave", "authority", "B left; a message citing the view after the leave is invalid.")
    base(s)
    s.lea("leaveB", "B", T)
    s.msg("m1", "B", 1, ["leaveB"])
    s.recv("m1", {"verdict": "invalid", "reason": "author_not_member"})
    out.append(s)

    s = S("author-rejoined-three-views", "authority",
          "B is removed and added again. A view before the removal and a view after the re-add are valid; the view in between is not.")
    base(s)
    s.rem("remB", "A", T, "B")
    s.add("addB2", "A", ["remB"], "B")
    s.msg("b1", "B", 1, T)
    s.msg("b2", "B", 2, ["remB"])
    s.msg("b3", "B", 3, ["addB2"])
    s.recv("b1", {"verdict": "accepted"})
    s.recv("b2", {"verdict": "invalid", "reason": "author_not_member"})
    s.recv("b3", {"verdict": "accepted"})
    out.append(s)

    s = S("view-unknown-log-tip-then-membership-arrives", "authority",
          "The cited tip is not held: buffered, no receipt, no ID claimed. After the membership event arrives the same bytes are accepted.")
    base(s)
    s.msg("m1", "B", 1, T)
    s.defer("addD")
    s.recv("m1", {"verdict": "buffered", "reason": "unknown_log_tip", "receipt": False, "held": False})
    s.st("add_membership", **s.late("addD"))
    s.recv("m1", {"verdict": "accepted", "state": "visible", "receipt": True})
    out.append(s)

    s = S("view-ancestry-incomplete", "authority",
          "The cited event waits for a missing parent (addC), so it is not held: the prefix is an unknown log tip and the message is buffered.")
    base(s)
    s.defer("addC")
    s.msg("m1", "B", 1, T)
    s.recv("m1", {"verdict": "buffered", "reason": "unknown_log_tip", "receipt": False, "held": False})
    s.st("add_membership", **s.late("addC"))
    s.recv("m1", {"verdict": "accepted"})
    out.append(s)

    s = S("view-one-of-two-tips-unknown", "authority", "Two tips cited, one unknown: buffered.")
    base(s)
    s.msg("m1", "B", 1, sorted([s.e["addD"][:8], fake("nosuchtip", 8)]))
    s.recv("m1", {"verdict": "buffered", "reason": "unknown_log_tip"})
    out.append(s)

    s = S("view-tips-not-an-antichain", "authority", "The cited tips include an ancestor of another tip; the view is a closure, so it is accepted.")
    base(s)
    s.msg("m1", "B", 1, ["create", "addB", "addD"])
    s.recv("m1", {"verdict": "accepted"})
    out.append(s)

    s = S("view-differs-from-final-log-rejected-add", "authority",
          "M's add is rejected in the full log (it races C's removal) but is accepted in the view that cites it: M's message is valid there; a view that also cites the removal rejects M.")
    s.create("create", "A")
    s.add("addB", "A", ["create"], "B")
    s.add("addC", "A", ["addB"], "C")
    s.pro("proC", "A", ["addC"], "C")
    s.rem("remC", "A", ["proC"], "C")
    s.add("addM", "C", ["proC"], "M")
    s.msg("m1", "M", 1, ["addM"])
    s.msg("m2", "M", 2, ["addM", "remC"])
    s.msg("c1", "C", 1, ["proC"])
    s.recv("m1", {"verdict": "accepted"})
    s.recv("m2", {"verdict": "invalid", "reason": "author_not_member"})
    s.recv("c1", {"verdict": "accepted"})
    out.append(s)

    s = S("view-tip-prefixes-unique-none-ambiguous", "authority",
          "The prefix-match rule on its own: one match is unique, none is unknown, two or more is ambiguous (a real 8-byte collision cannot be generated).")
    base(s)
    a = bytes([1, 2, 3, 4, 5, 6, 7, 8]) + fake("p1", 24)
    b = bytes([1, 2, 3, 4, 5, 6, 7, 8]) + fake("p2", 24)
    c = fake("p3", 32)
    ids = [a.hex(), b.hex(), c.hex()]
    s.st("prefix_match", {"result": "ambiguous"}, ids=ids, prefix=a[:8].hex())
    s.st("prefix_match", {"result": "unique"}, ids=ids, prefix=c[:8].hex())
    s.st("prefix_match", {"result": "none"}, ids=ids, prefix=fake("p4", 8).hex())
    s.st("prefix_match", {"result": "unique"}, ids=ids, prefix=a[:9].hex())
    out.append(s)

    s = S("receive-wrong-group", "authority", "A valid item for another group is dropped by the strict check of the expected group.")
    base(s)
    other = S("other-group-source", "authority", "x")
    base(other)
    other.msg("x1", "B", 1, T)
    s.recv(other.items["x1"][0], {"verdict": "malformed", "reason": "wrong_group"})
    out.append(s)
    return out


# ==============================================================================================================
# retract
# ==============================================================================================================
def sc_retract():
    out = []
    Bn, An, Cn = ID("B").node_id.hex(), ID("A").node_id.hex(), ID("C").node_id.hex()

    s = S("retract-by-author", "retract", "B retracts B's own message; the app is told, the stored copy shrinks to the stub, previous copies are beyond recall.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "B", 2, T, "m1", seen=["m1"])
    s.recv("m1", {"state": "visible"})
    s.recv("r1", {"verdict": "accepted", "state": "retract_applied", "events": [{"type": "group_msg_retracted", "by": Bn, "by_admin": False}]})
    s.recv("r1", {"verdict": "duplicate"})
    s.final(m1={"status": "retracted", "has_text": True, "app_visible": False, "beyond_recall": True, "serve_form": "retracted_stub"})
    out.append(s)

    s = S("retract-then-forget-erases-copy", "retract", "A retracted message's retained copy is erased when the app forgets it; the stub and the retract stay and the stub is still served.")
    base_admins(s)
    s.msg("m1", "B", 1, T, "words")
    s.retr("r1", "B", 2, T, "m1")
    s.recv("m1")
    s.recv("r1", {"state": "retract_applied"})
    s.st("forget", {"result": "forgotten"}, msg_id=s.mid("m1"))
    s.final(m1={"status": "retracted", "has_text": False, "beyond_recall": True, "serve_form": "retracted_stub"})
    out.append(s)

    s = S("retract-by-admin-of-other", "retract", "Admin A retracts B's message: by_admin is true.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "A", 1, T, "m1", seen=["m1"])
    s.recv("m1")
    s.recv("r1", {"verdict": "accepted", "state": "retract_applied", "events": [{"by": An, "by_admin": True}]})
    out.append(s)

    s = S("retract-by-non-admin-non-author", "retract", "D (member) tries to retract B's message: invalid, B's message stays visible.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "D", 1, T, "m1", seen=["m1"])
    s.recv("m1")
    s.recv("r1", {"verdict": "invalid", "reason": "retract_not_authorized", "receipt": False, "held": False})
    s.final(m1={"status": "visible"})
    out.append(s)

    s = S("retract-by-admin-of-own", "retract", "An admin retracting their own message is a self-retract (by_admin false).")
    base_admins(s)
    s.msg("m1", "A", 1, T)
    s.retr("r1", "A", 2, T, "m1", seen=["m1"])
    s.recv("m1")
    s.recv("r1", {"state": "retract_applied", "events": [{"by": An, "by_admin": False}]})
    out.append(s)

    s = S("retract-early-admin-then-target", "retract",
          "An admin's retract arrives first: authority is proven without the target; the target then arrives and its text is never shown or served.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "A", 1, T, "m1")
    s.recv("r1", {"verdict": "accepted", "state": "retract_early", "events": []})
    s.recv("m1", {"verdict": "accepted", "state": "retracted_on_arrival", "receipt": True, "events": []})
    s.st("serve", {"result": "serve", "form": "retracted_stub"}, requester=ID("D").node_id.hex(), msg_id=s.mid("m1"))
    s.final(m1={"status": "retracted", "has_text": False, "beyond_recall": False})
    out.append(s)

    s = S("retract-early-by-author-then-target", "retract",
          "B's own retract arrives before B's message (not an admin): kept pending, then applied when the target proves the same author.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "B", 2, T, "m1")
    s.recv("r1", {"verdict": "accepted", "state": "retract_pending"})
    s.recv("m1", {"verdict": "accepted", "state": "retracted_on_arrival"})
    s.final_raw(pending_retracts=[])
    out.append(s)

    s = S("retract-early-by-other-then-target", "retract",
          "D's retract of B's message arrives first and waits; B's message then arrives, the retract is discarded and the message is delivered normally.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "D", 1, T, "m1")
    s.recv("r1", {"verdict": "accepted", "state": "retract_pending"})
    s.recv("m1", {"verdict": "accepted", "state": "visible", "events": [{"type": "pending_retract_discarded"}, {"type": "group_msg_received"}]})
    s.final_raw(pending_retracts=[])
    s.final(m1={"status": "visible"})
    out.append(s)

    s = S("retract-pending-limit-64", "retract", "The 65th pending retract of a group is refused (64 pending retracts per group).")
    base_admins(s)
    for i in range(1, 66):
        s.retr("p%d" % i, "D", i, T, fake("pendtarget%d" % i))
        s.recv("p%d" % i, {"verdict": "accepted", "state": "retract_pending"} if i <= 64 else {"verdict": "refused", "reason": "pending_retracts_full", "held": False})
    out.append(s)

    s = S("retract-by-removed-admin-valid-at-view", "retract", "C was an admin and was removed later; C's retract cites the earlier view and is valid.")
    base_admins(s)
    s.rem("remC", "A", T, "C")
    s.msg("m1", "B", 1, T)
    s.retr("r1", "C", 1, T, "m1")
    s.recv("m1")
    s.recv("r1", {"verdict": "accepted", "state": "retract_applied", "events": [{"by": Cn, "by_admin": True}]})
    out.append(s)

    s = S("retract-by-demoted-admin-at-new-view", "retract", "C was demoted; a retract citing the view after the demotion has no admin authority (target held: invalid; target unknown: pending).")
    base_admins(s)
    s.dem("demC", "A", T, "C")
    s.msg("m1", "B", 1, T)
    s.retr("r1", "C", 1, ["demC"], "m1")
    s.retr("r2", "C", 2, ["demC"], fake("unknowntarget"))
    s.recv("m1")
    s.recv("r1", {"verdict": "invalid", "reason": "retract_not_authorized"})
    s.recv("r2", {"verdict": "accepted", "state": "retract_pending"})
    out.append(s)

    s = S("retract-of-a-retract", "retract", "A retract whose held target is itself a retract is invalid.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "B", 2, T, "m1")
    s.retr("r2", "B", 3, T, "r1")
    s.recv("m1")
    s.recv("r1", {"state": "retract_applied"})
    s.recv("r2", {"verdict": "invalid", "reason": "retract_target_not_message"})
    out.append(s)

    s = S("retract-twice-second-recorded", "retract", "Two admins retract one message: the first applies, the second is recorded without effect.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "A", 1, T, "m1")
    s.retr("r2", "C", 1, T, "m1")
    s.recv("m1")
    s.recv("r1", {"state": "retract_applied", "events": [{"by": An}]})
    s.recv("r2", {"verdict": "accepted", "state": "retract_recorded", "events": []})
    out.append(s)

    s = S("retract-then-target-copy-again", "retract", "A retracted message arrives again: duplicate, no text, no app event.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "B", 2, T, "m1")
    s.recv("m1")
    s.recv("r1")
    s.recv("m1", {"verdict": "duplicate", "state": "retracted", "receipt": True, "events": []})
    out.append(s)

    s = S("retract-author-removed-at-view", "retract", "A retract by a member the cited view has already removed is invalid.")
    base_admins(s)
    s.rem("remB", "A", T, "B")
    s.msg("m1", "B", 1, T)
    s.retr("r1", "B", 2, ["remB"], "m1")
    s.recv("m1")
    s.recv("r1", {"verdict": "invalid", "reason": "author_not_member"})
    out.append(s)

    # ---- catch-up item: retracted_stub { stub, retract_wire } ----
    s = S("stub-catchup-by-author", "retract", "A phone that never held the text receives stub + author retract: verified, stored text-free, served on.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "B", 2, T, "m1", seen=["m1"])
    s.recv_stub("m1", "r1", {"verdict": "accepted", "state": "retracted_stub_stored", "which": "stub", "retract": {"state": "retract_early"}})
    s.st("serve", {"result": "serve", "form": "retracted_stub"}, requester=ID("C").node_id.hex(), msg_id=s.mid("m1"))
    s.final(m1={"status": "retracted", "has_text": False})
    out.append(s)

    s = S("stub-catchup-by-admin", "retract", "Stub + retract by an admin of another member's message.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "A", 1, T, "m1")
    s.recv_stub("m1", "r1", {"verdict": "accepted", "state": "retracted_stub_stored"})
    out.append(s)

    s = S("stub-catchup-target-mismatch", "retract", "The retract names a different message than the stub.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "A", 1, T, fake("othertarget"))
    s.recv_stub("m1", "r1", {"verdict": "invalid", "reason": "target_mismatch"})
    out.append(s)

    s = S("stub-catchup-retract-not-authorized", "retract", "The retract is by a member who is neither the author nor an admin.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "D", 1, T, "m1")
    s.recv_stub("m1", "r1", {"verdict": "invalid", "reason": "retract_not_authorized"})
    out.append(s)

    s = S("stub-catchup-bad-stub-signature", "retract", "The stub's signature is damaged: nothing is stored.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "B", 2, T, "m1")
    st = bytearray(s.items["m1"][1].stub_bytes())
    st[-5] ^= 1
    s.st("receive_stub", {"verdict": "invalid", "reason": "bad_signature", "which": "stub"}, stub=bytes(st).hex(), **s._w("r1", "retract"))
    s.final_raw(records=[])
    out.append(s)

    s = S("stub-catchup-retract-wire-is-a-message", "retract", "The retract_wire field holds a message.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.msg("m2", "B", 2, T)
    s.recv_stub("m1", "m2", {"verdict": "malformed", "reason": "retract_wire_not_retract", "which": "retract"})
    out.append(s)

    s = S("stub-catchup-stub-with-trailing-byte", "retract", "A stub with a trailing byte is malformed.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "B", 2, T, "m1")
    s.st("receive_stub", {"verdict": "malformed", "reason": "trailing_bytes", "which": "stub"},
         stub=(s.items["m1"][1].stub_bytes() + b"\x00").hex(), **s._w("r1", "retract"))
    out.append(s)

    s = S("stub-catchup-text-already-held", "retract", "The store holds the text; stub + retract arrive: the retract is applied and the app is told.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "A", 1, T, "m1")
    s.recv("m1")
    s.recv_stub("m1", "r1", {"verdict": "accepted", "state": "retract_applied", "events": [{"type": "group_msg_retracted", "by_admin": True}]})
    out.append(s)

    s = S("stub-catchup-by-blocked-author", "retract", "B is blocked: the verified stub is kept hidden, with the retract attached; the app sees nothing.")
    base_admins(s)
    s.blocked = ["B"]
    s.msg("m1", "B", 1, T)
    s.retr("r1", "B", 2, T, "m1")
    s.recv_stub("m1", "r1", {"verdict": "accepted", "state": "hidden_stub", "events": []})
    out.append(s)
    return out


# ==============================================================================================================
# ordering, duplicates, equivocation
# ==============================================================================================================
def sc_order():
    out = []
    s = S("duplicate-copy", "order", "A copy of a held message is a duplicate: nothing stored, no app event, the receipt is sent again.")
    base(s)
    s.msg("m1", "B", 1, T)
    s.recv("m1", {"state": "visible", "events": [{"type": "group_msg_received"}]})
    s.recv("m1", {"verdict": "duplicate", "reason": "same_msg_id", "receipt": True, "events": []})
    out.append(s)

    s = S("equivocation-two-then-third-ignored", "order", "B signs three different messages with seq 1: two are stored with an author_fork conflict, the third is ignored.")
    base(s)
    s.msg("m1a", "B", 1, T, "yes")
    s.msg("m1b", "B", 1, T, "no")
    s.msg("m1c", "B", 1, T, "maybe")
    s.recv("m1a", {"verdict": "accepted", "fork": False})
    s.recv("m1b", {"verdict": "accepted", "fork": True, "events": [{"type": "conflict", "kind": "author_fork", "seq": 1}, {"type": "group_msg_received"}]})
    s.recv("m1c", {"verdict": "ignored", "reason": "fork_limit", "receipt": True, "held": False})
    out.append(s)

    s = S("equivocation-message-and-retract-same-seq", "order", "A message and a retract by B with the same seq are an equivocation too.")
    base(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "B", 1, T, fake("t"))
    s.recv("m1")
    s.recv("r1", {"verdict": "accepted", "fork": True, "events": [{"type": "conflict", "kind": "author_fork"}]})
    out.append(s)

    s = S("out-of-order-reply-first", "order", "A reply citing a message not yet held is accepted; the missing citation is an unresolved gap until the cited message arrives.")
    base(s)
    s.msg("m1", "B", 1, T)
    s.msg("m2", "C", 1, T, seen=["m1"])
    s.recv("m2", {"verdict": "accepted"})
    s.st("gap_report", {"cited": [{"state": "unresolved_gap"}]})
    s.recv("m1", {"verdict": "accepted"})
    s.st("gap_report", {"cited": [{"state": "held"}]})
    out.append(s)
    return out


# ==============================================================================================================
# blocked authors
# ==============================================================================================================
def sc_blocked():
    out = []
    s = S("blocked-author-hidden-stub", "blocked", "B is blocked: the message is verified and receipted, kept as a stub (no salt, no text), never shown to the app.")
    base(s)
    s.blocked = ["B"]
    s.msg("m1", "B", 1, T)
    s.recv("m1", {"verdict": "accepted", "state": "hidden_stub", "receipt": True, "events": []})
    s.final(m1={"status": "hidden", "app_visible": False, "has_text": False, "serve_form": None})
    out.append(s)

    s = S("blocked-author-reply-leaves-no-gap", "blocked", "C replies to a blocked author's message: the cited fingerprint is held as a hidden stub, so no gap or retry.")
    base(s)
    s.blocked = ["B"]
    s.msg("m1", "B", 1, T)
    s.msg("m2", "C", 1, T, seen=["m1"])
    s.recv("m1")
    s.recv("m2", {"state": "visible"})
    s.st("gap_report", {"cited": [{"state": "hidden_stub"}], "events": []})
    out.append(s)

    s = S("blocked-admin-retract-still-applies", "blocked", "A is blocked but A's admin retract of B's message still applies; the app event hides the actor.")
    base_admins(s)
    s.blocked = ["A"]
    s.msg("m1", "B", 1, T)
    s.retr("r1", "A", 1, T, "m1")
    s.recv("m1", {"state": "visible"})
    s.recv("r1", {"state": "retract_applied", "events": [{"type": "group_msg_retracted", "by": None, "by_admin": True}]})
    out.append(s)

    s = S("blocked-then-unblocked-old-stays-hidden", "blocked", "Unblocking lets future messages through; a hidden stub stays hidden and its copy is a duplicate.")
    base(s)
    s.blocked = ["B"]
    s.msg("m1", "B", 1, T)
    s.msg("m2", "B", 2, T, seen=["m1"])
    s.recv("m1", {"state": "hidden_stub"})
    s.st("set_blocked", nodes=[])
    s.recv("m2", {"state": "visible"})
    s.recv("m1", {"verdict": "duplicate", "state": "hidden"})
    out.append(s)

    s = S("blocked-hidden-then-retracted-serves-proof", "blocked", "A hidden stub with a valid retract attached can be served as retracted_stub; a hidden stub alone cannot.")
    base_admins(s)
    s.blocked = ["B"]
    s.msg("m1", "B", 1, T)
    s.msg("m2", "B", 2, T)
    s.retr("r1", "B", 3, T, "m1")
    s.recv("m1")
    s.recv("m2")
    s.st("serve", {"result": "unavailable", "internal_reason": "hidden_or_forgotten_stub_without_retract"}, requester=ID("C").node_id.hex(), msg_id=s.mid("m1"))
    s.recv("r1", {"state": "retract_applied", "events": []})
    s.st("serve", {"result": "serve", "form": "retracted_stub"}, requester=ID("C").node_id.hex(), msg_id=s.mid("m1"))
    s.st("serve", {"result": "unavailable"}, requester=ID("C").node_id.hex(), msg_id=s.mid("m2"))
    out.append(s)
    return out


# ==============================================================================================================
# watermark (D-41 GM-Q4)
# ==============================================================================================================
def sc_watermark():
    out = []
    Bh = ID("B").node_id.hex()
    s = S("watermark-late-copy-refused", "watermark", "After records up to seq 2 of B are pruned, a late copy of seq 1 is refused as an unavailable gap; a held seq 3 is a duplicate; seq 4 is fine.")
    base(s)
    s.msg("m1", "B", 1, T)
    s.msg("m2", "B", 2, T, seen=["m1"])
    s.msg("m3", "B", 3, T, seen=["m2"])
    s.msg("m4", "B", 4, T, seen=["m3"])
    for n in ("m1", "m2", "m3"):
        s.recv(n)
    s.st("evict", {"watermark": 2}, author=Bh, through_seq=2)
    s.recv("m1", {"verdict": "refused", "reason": "unavailable_gap", "receipt": False, "held": False, "events": [{"type": "group_msg_gap"}]})
    s.recv("m3", {"verdict": "duplicate"})
    s.recv("m4", {"verdict": "accepted", "state": "visible"})
    out.append(s)

    s = S("watermark-retracted-text-never-returns", "watermark", "A retracted message and its retract were pruned; a late copy of the message is refused, so its text cannot reappear.")
    base(s)
    s.msg("m1", "B", 1, T, "secret")
    s.retr("r1", "B", 2, T, "m1")
    s.recv("m1")
    s.recv("r1", {"state": "retract_applied"})
    s.st("evict", {"watermark": 2}, author=Bh, through_seq=2)
    s.recv("m1", {"verdict": "refused", "reason": "unavailable_gap"})
    s.final_raw(records=[])
    out.append(s)

    s = S("watermark-per-author", "watermark", "The watermark belongs to one author: C's seq 1 is judged normally.")
    base(s)
    s.msg("b5", "B", 5, T)
    s.msg("b6", "B", 6, T)
    s.msg("c1", "C", 1, T)
    s.st("evict", {"watermark": 5}, author=Bh, through_seq=5)
    s.recv("b5", {"verdict": "refused", "reason": "unavailable_gap"})
    s.recv("b6", {"verdict": "accepted"})
    s.recv("c1", {"verdict": "accepted"})
    out.append(s)

    s = S("watermark-hidden-stub-pruned-stays-out", "watermark", "A hidden stub of a blocked author was pruned; after unblocking, the late copy is refused rather than shown.")
    base(s)
    s.blocked = ["B"]
    s.msg("m1", "B", 1, T)
    s.recv("m1", {"state": "hidden_stub"})
    s.st("evict", author=Bh, through_seq=1)
    s.st("set_blocked", nodes=[])
    s.recv("m1", {"verdict": "refused", "reason": "unavailable_gap"})
    out.append(s)

    s = S("watermark-late-retract-refused", "watermark", "A retract at or below the watermark that is not held is refused too.")
    base(s)
    s.msg("m1", "B", 1, T)
    s.retr("r1", "B", 2, T, "m1")
    s.recv("m1")
    s.st("evict", author=Bh, through_seq=3)
    s.recv("r1", {"verdict": "refused", "reason": "unavailable_gap"})
    out.append(s)

    s = S("watermark-fork-evidence-pruned", "watermark", "The first of two same-seq messages was pruned: the second can no longer be told from a fork, so it is refused.")
    base(s)
    s.msg("m1a", "B", 1, T, "yes")
    s.msg("m1b", "B", 1, T, "no")
    s.recv("m1a")
    s.st("evict", author=Bh, through_seq=1)
    s.recv("m1b", {"verdict": "refused", "reason": "unavailable_gap"})
    out.append(s)

    s = S("forgotten-message-copy-is-duplicate", "watermark", "The app forgets a message: the stub stays, the text and salt are dropped, a new copy is a duplicate.")
    base(s)
    s.msg("m1", "B", 1, T)
    s.recv("m1")
    s.st("forget", {"result": "forgotten"}, msg_id=s.mid("m1"))
    s.recv("m1", {"verdict": "duplicate", "state": "forgotten", "events": []})
    s.final(m1={"status": "forgotten", "has_text": False, "app_visible": False})
    out.append(s)
    return out


# ==============================================================================================================
# GM-R11 states
# ==============================================================================================================
def sc_gaps():
    out = []
    s = S("gap-pre-join-boundary-proven", "gaps", "D joined after B's first message. The pre-join straggler is kept as a boundary marker, so C's later citation of it is a proven pre-join boundary, not a gap.")
    s.create("create", "A")
    s.add("addB", "A", ["create"], "B")
    s.add("addC", "A", ["addB"], "C")
    s.add("addD", "A", ["addC"], "D")
    s.receiver = "D"
    s.msg("old", "B", 1, ["addC"])
    s.msg("new", "C", 1, ["addD"], seen=["old"])
    s.recv("old", {"verdict": "accepted", "state": "pre_join_marker"})
    s.recv("new", {"state": "visible"})
    s.st("gap_report", {"cited": [{"state": "pre_join_boundary"}]})
    s.final(old={"status": "pre_join", "app_visible": False}, new={"status": "visible"})
    out.append(s)

    s = S("gap-unproven-citation-is-unresolved-then-reported", "gaps", "Without any proof, a missing citation is an unresolved gap (bounded retry); only after the retry budget and an unavailable answer is it reported.")
    s.create("create", "A")
    s.add("addB", "A", ["create"], "B")
    s.add("addC", "A", ["addB"], "C")
    s.add("addD", "A", ["addC"], "D")
    s.receiver = "D"
    s.msg("old", "B", 1, ["addC"])
    s.msg("new", "C", 1, ["addD"], seen=["old"])
    s.recv("new", {"state": "visible"})
    s.st("gap_report", {"cited": [{"state": "unresolved_gap"}], "events": []})
    s.st("gap_report", {"cited": [{"state": "reported_gap"}], "events": [{"type": "group_msg_gap"}]}, unavailable=[s.fp("old")], retries_exhausted=True)
    s.st("gap_report", {"cited": [{"state": "unresolved_gap"}]}, unavailable=[s.fp("old")], retries_exhausted=False)
    out.append(s)

    s = S("gap-states-of-held-stubs", "gaps", "One message cites a visible, a hidden, a forgotten and a retracted item: four distinct held states, no gap.")
    base_admins(s)
    s.blocked = ["B"]
    s.msg("hid", "B", 1, T)
    s.msg("vis", "C", 1, T)
    s.msg("fgt", "C", 2, T, seen=["vis"])
    s.msg("ret", "D", 1, T)
    s.retr("r1", "D", 2, T, "ret", seen=["ret"])
    s.msg("top", "A", 1, T, seen=["hid", "vis", "fgt", "ret"])
    for n in ("hid", "vis", "fgt", "ret", "r1"):
        s.recv(n)
    s.st("forget", {"result": "forgotten"}, msg_id=s.mid("fgt"))
    s.recv("top")
    s.st("gap_report", {"events": []})
    out.append(s)

    s = S("gap-reserved-unused-sequence", "gaps", "B's seq 3 cites B's own seq 1 as its latest tip, so seq 2 was never written: a reserved unused sequence, not a gap.")
    base(s)
    s.msg("m1", "B", 1, T)
    s.msg("m3", "B", 3, T, seen=["m1"])
    s.recv("m1")
    s.recv("m3")
    s.st("gap_report", {"authors": {ID("B").node_id.hex(): {"reserved_unused": [2], "gaps": [], "highest_contiguous": 3}}})
    out.append(s)

    s = S("gap-sequence-hole-without-evidence", "gaps", "B's seq 3 does not cite seq 1: seq 2 may exist, so it is an unresolved gap; after the retry budget it is reported.")
    base(s)
    s.msg("m1", "B", 1, T)
    s.msg("m3", "B", 3, T)
    s.recv("m1")
    s.recv("m3")
    Bh = ID("B").node_id.hex()
    s.st("gap_report", {"authors": {Bh: {"gaps": [{"seq": 2, "state": "unresolved_gap"}], "highest_contiguous": 1}}})
    s.st("gap_report", {"authors": {Bh: {"gaps": [{"seq": 2, "state": "reported_gap"}]}}, "events": [{"type": "group_msg_gap"}]}, retries_exhausted=True)
    out.append(s)

    s = S("gap-below-watermark-is-settled", "gaps", "Sequences at or below the watermark are not reported as gaps again.")
    base(s)
    s.msg("m1", "B", 1, T)
    s.msg("m4", "B", 4, T)
    s.recv("m1")
    s.recv("m4")
    s.st("evict", author=ID("B").node_id.hex(), through_seq=2)
    s.st("gap_report", {"authors": {ID("B").node_id.hex(): {"watermark": 2, "gaps": [{"seq": 3, "state": "unresolved_gap"}]}}})
    out.append(s)
    return out


# ==============================================================================================================
# catch-up serving (Decision 4)
# ==============================================================================================================
def sc_serve():
    out = []
    s = S("serve-pre-join-newcomer", "serve", "D was added after b1: D asks for b1 and gets 'unavailable' (the same answer as for unknown); b2 and C's request are served.")
    s.create("create", "A")
    s.add("addB", "A", ["create"], "B")
    s.add("addC", "A", ["addB"], "C")
    s.msg("b1", "B", 1, ["addC"])
    s.add("addD", "A", ["addC"], "D")
    s.msg("b2", "B", 2, ["addD"], seen=["b1"])
    s.recv("b1")
    s.recv("b2")
    D, C = ID("D").node_id.hex(), ID("C").node_id.hex()
    s.st("serve", {"result": "unavailable", "internal_reason": "requester_not_member_at_view"}, requester=D, msg_id=s.mid("b1"))
    s.st("serve", {"result": "serve", "form": "message"}, requester=D, msg_id=s.mid("b2"))
    s.st("serve", {"result": "serve", "form": "message"}, requester=C, msg_id=s.mid("b1"))
    s.st("serve", {"result": "unavailable", "internal_reason": "requester_not_current_member"}, requester=ID("Z").node_id.hex(), msg_id=s.mid("b2"))
    s.st("serve", {"result": "unavailable", "internal_reason": "not_held"}, requester=D, msg_id=fake("unknownmsg").hex())
    out.append(s)

    s = S("serve-rejoined-member-interim-history", "serve", "B was removed and re-added: B gets history from before the removal and after the re-add, never the messages sent while B was out.")
    base(s)
    s.msg("x1", "C", 1, T)
    s.rem("remB", "A", T, "B")
    s.msg("x2", "C", 2, ["remB"], seen=["x1"])
    s.add("addB2", "A", ["remB"], "B")
    s.msg("x3", "C", 3, ["addB2"], seen=["x2"])
    for n in ("x1", "x2", "x3"):
        s.recv(n)
    B = ID("B").node_id.hex()
    s.st("serve", {"result": "serve"}, requester=B, msg_id=s.mid("x1"))
    s.st("serve", {"result": "unavailable", "internal_reason": "requester_not_member_at_view"}, requester=B, msg_id=s.mid("x2"))
    s.st("serve", {"result": "serve"}, requester=B, msg_id=s.mid("x3"))
    out.append(s)

    s = S("serve-removed-requester", "serve", "B was removed and is no longer a member: nothing is served, even for a view in which B was a member.")
    base(s)
    s.msg("x1", "C", 1, T)
    s.rem("remB", "A", T, "B")
    s.recv("x1")
    s.st("serve", {"result": "unavailable", "internal_reason": "requester_not_current_member"}, requester=ID("B").node_id.hex(), msg_id=s.mid("x1"))
    out.append(s)

    s = S("serve-retracted-sends-only-stub", "serve", "A retracted message is served as retracted_stub: the stub (M || signature) and the retract, no salt, no text.")
    base_admins(s)
    s.msg("x1", "B", 1, T, "private words")
    s.retr("r1", "A", 1, T, "x1")
    s.recv("x1")
    s.recv("r1")
    s.st("serve", {"result": "serve", "form": "retracted_stub", "wire": s.items["x1"][1].stub_bytes().hex(), "retract_wire": s.items["r1"][0].hex()},
         requester=ID("C").node_id.hex(), msg_id=s.mid("x1"))
    out.append(s)

    s = S("serve-forgotten-message", "serve", "A forgotten message (text dropped, stub kept) cannot be served.")
    base(s)
    s.msg("x1", "B", 1, T)
    s.recv("x1")
    s.st("forget", msg_id=s.mid("x1"))
    s.st("serve", {"result": "unavailable"}, requester=ID("C").node_id.hex(), msg_id=s.mid("x1"))
    out.append(s)
    return out


# ==============================================================================================================
# author side: seq, seen, log_tips and the D-41 deferrals
# ==============================================================================================================
def sc_plan():
    out = []
    s = S("plan-basic-roundtrip", "plan", "B plans a send after receiving one message, signs it and the store accepts the bytes it produced.")
    base(s)
    s.msg("m1", "C", 1, T)
    s.recv("m1")
    s.st("plan_send", {"verdict": "ok", "seen": [s.fp("m1")], "log_tips": [s.e["addD"][:8].hex()], "seq": 1}, name="p1", author=ID("B").node_id.hex(),
         kind="message", next_seq=1, sign={"signer": "B", "salt": s.salt("p1").hex(), "text_hex": b"hi all".hex()})
    s.st("receive", {"verdict": "accepted", "state": "visible"}, ref="p1")
    s.st("plan_send", {"verdict": "ok", "seq": 2}, author=ID("B").node_id.hex(), kind="message", next_seq=2)
    out.append(s)

    def six_messages(s, cite=None):
        s.create("create", "A")
        prev = "create"
        for lab in "BCDEF":
            s.add("add" + lab, "A", [prev], lab)
            prev = "add" + lab
        for lab in "ABCDEF":
            seen = [cite[1]] if (cite and lab == cite[0]) else []
            s.msg("m" + lab, lab, 1, ["addF"], seen=seen)
            s.recv("m" + lab)

    s = S("plan-more-than-four-tips-keeps-own-latest", "plan", "Six message tips, MAX_SEEN is 4: B keeps B's own latest tip plus the three bytewise smallest others.")
    six_messages(s)
    fps = {l: s.items["m" + l][1].fp for l in "ABCDEF"}
    others = sorted(f for l, f in fps.items() if l != "B")[:3]
    s.st("plan_send", {"verdict": "ok", "seen": [f.hex() for f in sorted(others + [fps["B"]])]}, author=ID("B").node_id.hex(), kind="message", next_seq=2)
    out.append(s)

    s = S("plan-own-latest-no-longer-a-tip", "plan", "B's latest message is already cited by E, so it is not a tip: the four bytewise smallest tips are chosen.")
    s.create("create", "A")
    prev = "create"
    for lab in "BCDEF":
        s.add("add" + lab, "A", [prev], lab)
        prev = "add" + lab
    s.msg("mB", "B", 1, ["addF"])
    for lab in "ACDF":
        s.msg("m" + lab, lab, 1, ["addF"])
    s.msg("mE", "E", 1, ["addF"], seen=["mB"])
    for lab in "BACDFE":
        s.recv("m" + lab)
    tips = sorted(s.items["m" + l][1].fp for l in "ACDFE")
    s.st("plan_send", {"verdict": "ok", "seen": [f.hex() for f in tips[:4]]}, author=ID("B").node_id.hex(), kind="message", next_seq=2)
    out.append(s)

    s = S("plan-nine-open-branches-deferred-then-cleared", "plan",
          "D-41 GM-Q3: nine concurrent membership branches are open: the send is deferred (never eight arbitrary tips). One membership change that cites eight of them clears it.")
    s.create("create", "A")
    names = []
    for i in range(1, 10):
        s.add("c%d" % i, "A", ["create"], "X%d" % i)
        names.append("c%d" % i)
    s.st("plan_send", {"verdict": "deferred", "reason": "too_many_open_branches", "open_branches": 9}, author=ID("A").node_id.hex(), kind="message", next_seq=1)
    s.st("plan_send", {"verdict": "deferred", "reason": "too_many_open_branches"}, author=ID("A").node_id.hex(), kind="retract", next_seq=1, target=fake("anyt").hex())
    first8 = sorted(s.e[n] for n in names)[:8]
    # merge: an add by A that cites eight of the nine open tips
    ninth = [n for n in names if s.e[n] not in first8][0]
    wire = GM.build_wire(ID("A"), GM.ADD, s.gid, first8, identity=ID("Y").public, replaces=ZERO32, label=b"")
    s.wires["merge"] = wire
    s.e["merge"] = GM.event_id_of(wire[:-64])
    s.order.append("merge")
    s.defer("merge")
    s.st("add_membership", **s.late("merge"))
    s.st("plan_send", {"verdict": "ok", "open_branches": 2, "log_tips": sorted([s.e["merge"][:8].hex(), s.e[ninth][:8].hex()])},
         author=ID("A").node_id.hex(), kind="message", next_seq=1)
    out.append(s)

    s = S("plan-eight-open-branches-ok", "plan", "Exactly eight open branches fit in log_tips.")
    s.create("create", "A")
    names = []
    for i in range(1, 9):
        s.add("c%d" % i, "A", ["create"], "X%d" % i)
        names.append("c%d" % i)
    s.st("plan_send", {"verdict": "ok", "open_branches": 8, "log_tips": sorted(s.e[n][:8].hex() for n in names)}, author=ID("A").node_id.hex(), kind="message", next_seq=1)
    out.append(s)

    s = S("plan-author-not-member-at-own-view", "plan", "The author's own intended view no longer contains the author: refused before signing.")
    base(s)
    s.rem("remB", "A", T, "B")
    s.st("plan_send", {"verdict": "refused", "reason": "author_not_member_at_intended_view"}, author=ID("B").node_id.hex(), kind="message", next_seq=1)
    s.st("plan_send", {"verdict": "ok"}, author=ID("C").node_id.hex(), kind="message", next_seq=1)
    out.append(s)

    s = S("plan-retract-authority", "plan", "Who may plan a retract: the author of a held target, an admin for any target (even unseen); not another member; not a non-admin for an unseen target.")
    base_admins(s)
    s.msg("m1", "B", 1, T)
    s.recv("m1")
    t = s.mid("m1")
    s.st("plan_send", {"verdict": "ok"}, author=ID("B").node_id.hex(), kind="retract", next_seq=2, target=t)
    s.st("plan_send", {"verdict": "refused", "reason": "retract_not_authorized"}, author=ID("D").node_id.hex(), kind="retract", next_seq=1, target=t)
    s.st("plan_send", {"verdict": "ok"}, author=ID("A").node_id.hex(), kind="retract", next_seq=1, target=t)
    s.st("plan_send", {"verdict": "ok"}, author=ID("A").node_id.hex(), kind="retract", next_seq=2, target=fake("unseen").hex())
    s.st("plan_send", {"verdict": "refused", "reason": "retract_target_unknown_non_admin"}, author=ID("D").node_id.hex(), kind="retract", next_seq=1, target=fake("unseen").hex())
    out.append(s)

    s = S("plan-tips-leave-out-a-rejected-event-that-changes-nothing", "plan", "The send cites the accepted open branch (the removal), not the add it rejects: the accepted set already resolves to the same members.")
    s.create("create", "A")
    s.add("addB", "A", ["create"], "B")
    s.add("addC", "A", ["addB"], "C")
    s.pro("proC", "A", ["addC"], "C")
    s.rem("remC", "A", ["proC"], "C")
    s.add("addM", "C", ["proC"], "M")
    s.st("plan_send", {"verdict": "ok", "open_branches": 1, "log_tips": sorted([s.e["remC"][:8].hex()])}, author=ID("A").node_id.hex(), kind="message", next_seq=1)
    out.append(s)

    def admins3(s):
        """A creates the group; B (admin 2) and C (admin 3) are admins. View tip: proC."""
        s.create("create", "A")
        s.add("addB", "A", ["create"], "B")
        s.pro("proB", "A", ["addB"], "B")
        s.add("addC", "A", ["proB"], "C")
        s.pro("proC", "A", ["addC"], "C")

    for flavour in ("remove", "demote"):
        s = S("plan-tips-cite-a-shielding-rejected-senior-" + flavour, "plan",
              "Finding S-29: a rejected senior (A removes B, attacked by C) shields A's older add of D from B's concurrent removal of A. Citing only the accepted tips would drop D; the send also cites the rejected senior (%s flavour)." % flavour)
        admins3(s)
        s.add("x", "A", ["proC"], "D")
        s.rem("senior", "A", ["x"], "B")
        s.rem("junior", "B", ["proC"], "A")
        (s.rem if flavour == "remove" else s.dem)("other", "C", ["x"], "A")
        s.st("plan_send", {"verdict": "ok", "open_branches": 3, "log_tips": s.tips_hex("other", "junior", "senior")}, author=ID("C").node_id.hex(), kind="message", next_seq=1)
        out.append(s)

    s = S("plan-shield-and-nine-junk-leaves", "plan",
          "The shielding senior is cited and nine rejected leaves of the removed admin A (locally valid, rejected) are not.")
    admins3(s)
    s.add("x", "A", ["proC"], "D")
    s.rem("senior", "A", ["x"], "B")
    s.rem("junior", "B", ["proC"], "A")
    s.rem("other", "C", ["x"], "A")
    for i in range(1, 10):
        s.add("junk%d" % i, "A", ["x"], "J%d" % i)
    s.st("plan_send", {"verdict": "ok", "open_branches": 3, "log_tips": s.tips_hex("other", "junior", "senior")}, author=ID("C").node_id.hex(), kind="message", next_seq=1)
    out.append(s)

    s = S("plan-nine-rejected-leaves-of-a-removed-admin", "plan",
          "Nine adds signed by the removed admin B from the history before its removal are held, locally valid and rejected: they do not block a send, which cites the removal only.")
    admins3(s)
    s.rem("remB", "C", ["proC"], "B")
    for i in range(1, 10):
        s.add("junk%d" % i, "B", ["proC"], "J%d" % i)
    s.st("plan_send", {"verdict": "ok", "open_branches": 1, "log_tips": s.tips_hex("remB")}, author=ID("C").node_id.hex(), kind="message", next_seq=1)
    out.append(s)

    s = S("plan-nine-leaves-that-are-not-locally-valid", "plan",
          "Nine events by the removed admin B that cite its own removal (B is not a member in its own past) and nine by outsiders are held but not locally valid: never cited.")
    admins3(s)
    s.rem("remB", "C", ["proC"], "B")
    for i in range(1, 10):
        s.add("late%d" % i, "B", ["remB"], "L%d" % i)
        s.lea("out%d" % i, "O%d" % i, ["proC"])
    s.st("plan_send", {"verdict": "ok", "open_branches": 1, "log_tips": s.tips_hex("remB")}, author=ID("C").node_id.hex(), kind="message", next_seq=1)
    out.append(s)

    for forks, verdict in ((7, "ok"), (8, "deferred")):
        s = S("plan-rogue-admin-%d-needed-shields-%s" % (forks, "send" if verdict == "ok" else "defer"), "plan",
              "Finding (d): admin A forks %d branches (each adds a member), admins B and C remove A at once (B without seeing the forks, C having seen them), A then releases %d late 'A removes B' events from the forks. Each is locally valid, rejected and needed by itself; an honest change after the removals cites accepted tips only, so it never joins them. %s" % (
                  forks, forks,
                  "With seven the send cites eight tips (the honest change and the seven shields)." if verdict == "ok" else "With eight it would take nine tips: the send is deferred and no honest change clears it."))
        admins3(s)
        names = []
        for i in range(1, forks + 1):
            s.add("x%d" % i, "A", ["proC"], "F%d" % i)
            names.append("x%d" % i)
        s.rem("junior", "B", ["proC"], "A")
        s.rem("other", "C", names, "A")
        for i in range(1, forks + 1):
            s.rem("senior%d" % i, "A", ["x%d" % i], "B")
        s.add("later", "C", ["junior", "other"], "M")
        if verdict == "ok":
            s.st("plan_send", {"verdict": "ok", "open_branches": 8, "log_tips": s.tips_hex("later", *["senior%d" % i for i in range(1, forks + 1)])}, author=ID("C").node_id.hex(), kind="message", next_seq=1)
        else:
            s.st("plan_send", {"verdict": "deferred", "reason": "no_equivalent_tips"}, author=ID("C").node_id.hex(), kind="message", next_seq=1)
        out.append(s)

    s = S("plan-ignores-events-with-missing-parents", "plan", "An event waiting for a missing parent can neither be cited nor hide its parent's tip.")
    base(s)
    s.defer("addC")
    s.st("plan_send", {"verdict": "ok", "log_tips": [s.e["addB"][:8].hex()]}, author=ID("A").node_id.hex(), kind="message", next_seq=1)
    out.append(s)
    return out


ALL = [sc_encoding, sc_malformed, sc_authority, sc_retract, sc_order, sc_blocked, sc_watermark, sc_gaps, sc_serve, sc_plan]


def generate():
    scenarios = []
    for f in ALL:
        scenarios += f()
    names = [s.name for s in scenarios]
    assert len(names) == len(set(names)), "duplicate scenario names"
    ids = [{"label": l, "node_id": ID(l).node_id.hex(), "public_identity": ID(l).public.hex(), "seed": seed_of(l).hex()} for l in sorted(_IDS)]
    return {"format": R.IN_FORMAT, "identities": ids, "scenarios": [s.json() for s in scenarios]}


def main(argv):
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    default = os.path.join(root, "docs", "group-messages-transcript-input.json")
    args = [a for a in argv[1:] if not a.startswith("--")]
    path = args[0] if args else default
    text = R.dumps(generate())
    if "--check" in argv:
        with open(path) as f:
            same = f.read() == text
        print("input check", "ok" if same else "DIFFERENT")
        return 0 if same else 1
    with open(path, "w") as f:
        f.write(text)
    print("wrote %s (%d scenarios, %d bytes)" % (path, len(json.loads(text)["scenarios"]), len(text)))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
