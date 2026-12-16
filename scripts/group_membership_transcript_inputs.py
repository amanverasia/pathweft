#!/usr/bin/env python3
"""Generate docs/groups-membership-transcript-input.json, the shared input for cross-checking two
independent implementations of the group membership log (docs/groups-membership-spec.md section 11 item 9).
Deterministic: identities come from labelled SHA-256 seeds and every random choice comes from a SHA-256
counter generator (no `random`, no clocks, no hash-order dependence).

Run: python3 scripts/group_membership_transcript_inputs.py [OUTPUT_PATH]

Layout of the output (the full description, with the output layout, is at the top of
scripts/group_membership_reference.py). JSON, sorted keys, compact separators, ASCII, one final newline:
  {"format": "pathweft-group-membership-transcript-input/1",
   "identities": [{"label", "node_id", "public_identity"}],
   "scenarios": [{"name", "kind", "note", "group_id", "events": [hex wire], "names": [str],
                  "arrivals": [[index, ...]], "expect": {...}}]}
Identities: seed = SHA-256(b"pathweft/group-membership-transcript/identity/" + label); the keys are derived
as in identity v2. Seeds are test values and are not written to the file.

Scenario kinds
  example      worked examples 1 to 11 of section 5 plus 6b; "expect" holds the result the spec states:
               accepted [names], rejected {name: reason}, members [labels], admins [labels], conflicts [kinds],
               introduced_by {member label: introducer label}, admins_count, arrivals_equal_batch.
  finding      a regression case for a problem the reference found (S-29, decided D-19); "expect" is the result
               under the current rules, in the same form as for examples (see finding_6_stale()). Under the rules
               before D-19 both ended in a cycle and nothing was decided.
  local_rules  every row of the section 3 table accepted and rejected, plus signature, group and ancestor
               rules; "expect.verdicts" maps event name -> [verdict, reason].
  malformed    one event per malformed class of section 1 (each with exactly one defect, re-signed after
               mutation), oversized events and a maximum-size event; "expect.verdicts" as above.
  cap          the three validity caps (255 per author, 992 reserve, 1024 per group), "expect.verdicts".
  random       (60 plain and 40 duel-heavy ones) random DAGs from sparse member views (authors cite the tips of their own resolved view,
               some backdate or act on a stale view) with four arrival orders each (generation order,
               reversed, a shuffle, a shuffle with duplicates); in some of them one event is withheld.
"""
import hashlib, os, sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import group_membership_reference as R  # noqa: E402

PREFIX = b"pathweft/group-membership-transcript/"
ZERO32 = R.ZERO32
CHANNEL = b"org.example.chat"


# ---- deterministic randomness and identities ----------------------------------------------------------
class Rng:
    def __init__(self, label):
        self.seed, self.n = hashlib.sha256(PREFIX + b"rng/" + label.encode()).digest(), 0

    def _u64(self):
        self.n += 1
        return int.from_bytes(hashlib.sha256(self.seed + self.n.to_bytes(8, "big")).digest()[:8], "big")

    def below(self, n):
        lim = (1 << 64) - ((1 << 64) % n)
        while True:
            v = self._u64()
            if v < lim:
                return v % n

    def choice(self, seq):
        return seq[self.below(len(seq))]

    def shuffle(self, seq):
        for i in range(len(seq) - 1, 0, -1):
            j = self.below(i + 1)
            seq[i], seq[j] = seq[j], seq[i]
        return seq


_IDS = {}


def ID(label):
    if label not in _IDS:
        _IDS[label] = R.Identity(hashlib.sha256(PREFIX + b"identity/" + label.encode()).digest())
    return _IDS[label]


# ---- scenario builder ------------------------------------------------------------------------------------
class Scn:
    def __init__(self, name, kind, note):
        self.name, self.kind, self.note = name, kind, note
        self.events, self.names, self.ids = [], [], {}
        self.gid, self.expect, self.arrivals = None, {}, []

    def raw(self, name, wire):
        assert name not in self.ids, name
        self.events.append(bytes(wire))
        self.names.append(name)
        self.ids[name] = R.event_id_of(wire[:-64]) if len(wire) >= 131 else None
        return self.ids[name]

    def create(self, name, label, group_name=b"Test group"):
        ident = ID(label)
        wire = R.build_wire(ident, R.CREATE, ZERO32, [], name=group_name, channel=CHANNEL,
                            creator_identity=ident.public, nonce=hashlib.sha256(PREFIX + b"nonce/" + self.name.encode()).digest()[:16])
        i = self.raw(name, wire)
        self.gid = i
        return i

    def ev(self, name, by, t, parents, **fields):
        wire = R.build_wire(ID(by), t, self.gid, [self.ids[p] for p in parents], **fields)
        return self.raw(name, wire)

    def add(self, name, by, parents, who, label=b"", replaces=ZERO32):
        return self.ev(name, by, R.ADD, parents, identity=ID(who).public, replaces=replaces, label=label)

    def rem(self, name, by, parents, who):
        return self.ev(name, by, R.REMOVE, parents, target=ID(who).node_id)

    def pro(self, name, by, parents, who):
        return self.ev(name, by, R.PROMOTE, parents, target=ID(who).node_id)

    def dem(self, name, by, parents, who):
        return self.ev(name, by, R.DEMOTE, parents, target=ID(who).node_id)

    def lea(self, name, by, parents):
        return self.ev(name, by, R.LEAVE, parents)

    def json(self):
        d = {"name": self.name, "kind": self.kind, "note": self.note, "group_id": self.gid.hex(),
             "events": [w.hex() for w in self.events], "names": self.names}
        if self.arrivals:
            d["arrivals"] = self.arrivals
        if self.expect:
            d["expect"] = self.expect
        return d


# ---- worked examples (section 5) ---------------------------------------------------------------------
def base(name, note, label="A"):
    s = Scn(name, "example", note)
    s.create("create", label)
    return s


def example_1():
    s = base("example-1", "A(t) adds B, C and promotes C. A removes C; C, not having seen it, concurrently adds M (cites the promotion only).")
    s.add("add(B)", "A", ["create"], "B")
    s.add("add(C)", "A", ["add(B)"], "C")
    s.pro("promote(C)", "A", ["add(C)"], "C")
    s.rem("remove(C)", "A", ["promote(C)"], "C")
    s.add("add(M) by C", "C", ["promote(C)"], "M")
    s.expect = {"accepted": ["create", "add(B)", "add(C)", "promote(C)", "remove(C)"],
                "rejected": {"add(M) by C": "attacked"}, "members": ["A", "B"], "admins": ["A"]}
    return s


def example_2():
    s = base("example-2", "As example 1, but A saw C's add of M before removing C (the remove cites it).")
    s.add("add(B)", "A", ["create"], "B")
    s.add("add(C)", "A", ["add(B)"], "C")
    s.pro("promote(C)", "A", ["add(C)"], "C")
    s.add("add(M) by C", "C", ["promote(C)"], "M")
    s.rem("remove(C)", "A", ["promote(C)", "add(M) by C"], "C")
    s.expect = {"accepted": ["create", "add(B)", "add(C)", "promote(C)", "add(M) by C", "remove(C)"],
                "rejected": {}, "members": ["A", "B", "M"], "admins": ["A"], "introduced_by": {"M": "C"}}
    return s


def example_3():
    s = base("example-3", "A(t) promotes B and C. A removes C; C concurrently adds M. B writes add(N) citing C's add of M, then add(O) citing only accepted tips.")
    s.add("add(B)", "A", ["create"], "B")
    s.add("add(C)", "A", ["add(B)"], "C")
    s.pro("promote(B)", "A", ["add(C)"], "B")
    s.pro("promote(C)", "A", ["promote(B)"], "C")
    s.rem("remove(C)", "A", ["promote(C)"], "C")
    s.add("add(M) by C", "C", ["promote(C)"], "M")
    s.add("add(N) by B", "B", ["add(M) by C"], "N")
    s.add("add(O) by B", "B", ["remove(C)"], "O")
    s.expect = {"accepted": ["create", "add(B)", "add(C)", "promote(B)", "promote(C)", "remove(C)", "add(O) by B"],
                "rejected": {"add(M) by C": "attacked", "add(N) by B": "parent_rejected"},
                "members": ["A", "B", "O"], "admins": ["A", "B"]}
    return s


def example_4():
    s = base("example-4", "Admins A (creator) and B (promoted later). A removes B while B removes A.")
    s.add("add(B)", "A", ["create"], "B")
    s.pro("promote(B)", "A", ["add(B)"], "B")
    s.rem("remove(B) by A", "A", ["promote(B)"], "B")
    s.rem("remove(A) by B", "B", ["promote(B)"], "A")
    s.expect = {"accepted": ["remove(B) by A"], "rejected": {"remove(A) by B": "attacked"},
                "members": ["A"], "admins": ["A"], "conflicts": ["mutual_removal"]}
    return s


def example_5():
    s = base("example-5", "As example 4 but with a third admin K.")
    s.add("add(B)", "A", ["create"], "B")
    s.add("add(K)", "A", ["add(B)"], "K")
    s.pro("promote(B)", "A", ["add(K)"], "B")
    s.pro("promote(K)", "A", ["promote(B)"], "K")
    s.rem("remove(B) by A", "A", ["promote(K)"], "B")
    s.rem("remove(A) by B", "B", ["promote(K)"], "A")
    s.expect = {"accepted": ["remove(B) by A"], "rejected": {"remove(A) by B": "attacked"},
                "members": ["A", "K"], "admins": ["A", "K"], "conflicts": ["mutual_removal"]}
    return s


def example_6():
    s = base("example-6", "H (creator) and a compromised admin X. H removes X; X, with an old parent, writes remove(H) and another event.", "H")
    s.add("add(X)", "H", ["create"], "X")
    s.pro("promote(X)", "H", ["add(X)"], "X")
    s.rem("remove(X)", "H", ["promote(X)"], "X")
    s.rem("remove(H) by X", "X", ["promote(X)"], "H")
    s.add("add(Z) by X", "X", ["promote(X)"], "Z")
    s.expect = {"accepted": ["remove(X)"],
                "rejected": {"remove(H) by X": "attacked", "add(Z) by X": "attacked"},
                "members": ["H"], "admins": ["H"], "conflicts": ["mutual_removal"]}
    return s


def finding_stale_honest():
    # Regression case for S-29 (found by this reference, decided D-19). NOT in the spec's examples. No backdating
    # at all: B is honest but its view lags. A writes add(C), then removes B citing add(C). B, which has not seen
    # add(C), removes A at the same time. Under the old rule remove(A) by B (the junior side of the mutual pair)
    # still attacked add(C), an event in the past of the senior remove(B): a cycle, nothing happened. Under the
    # two-round rule (4.1) the junior does not attack the senior's past: remove(B) stands, remove(A) is attacked.
    s = Scn("finding-stale-honest", "finding", "A removes B after writing add(C); B, with a lagging view, removes A concurrently: the senior remove(B) stands and add(C) is kept (S-29, two-round rule).")
    s.create("create", "A")
    s.add("add(B)", "A", ["create"], "B")
    s.pro("promote(B)", "A", ["add(B)"], "B")
    s.add("add(C)", "A", ["promote(B)"], "C")
    s.rem("remove(B) by A", "A", ["add(C)"], "B")
    s.rem("remove(A) by B", "B", ["promote(B)"], "A")
    s.expect = {"accepted": ["create", "add(B)", "promote(B)", "add(C)", "remove(B) by A"],
                "rejected": {"remove(A) by B": "attacked"},
                "members": ["A", "C"], "admins": ["A"], "conflicts": ["mutual_removal"]}
    return s


def finding_6_stale():
    # Regression case for S-29 (D-19). Example 6 with one more honest event: H wrote add(Y) after X's old
    # parent and its remove(X) cites it. X's backdated remove(H) is concurrent with add(Y). Under the old rule it
    # attacked add(Y) (not a mutual pair with it) and a cycle left X an admin. Under the two-round rule X's
    # remove(H), the junior side, does not attack the past of H's remove(X): X is removed.
    s = Scn("finding-6-stale", "finding", "Example 6 where H had written add(Y) after X's old parent: remove(X) stands and X's backdated events are attacked (S-29, two-round rule).")
    s.create("create", "H")
    s.add("add(X)", "H", ["create"], "X")
    s.pro("promote(X)", "H", ["add(X)"], "X")
    s.add("add(Y)", "H", ["promote(X)"], "Y")
    s.rem("remove(X)", "H", ["add(Y)"], "X")
    s.rem("remove(H) by X", "X", ["promote(X)"], "H")
    s.add("add(Z) by X", "X", ["promote(X)"], "Z")
    s.expect = {"accepted": ["create", "add(X)", "promote(X)", "add(Y)", "remove(X)"],
                "rejected": {"remove(H) by X": "attacked", "add(Z) by X": "attacked"},
                "members": ["H", "Y"], "admins": ["H"], "conflicts": ["mutual_removal"]}
    return s


def _s29_head(s, labels, creator="S1"):
    """create, an add of every label, then a promote of every label; returns the name of the last event."""
    s.create("create", creator)
    prev = "create"
    for w in labels:
        s.add("add(%s)" % w, creator, [prev], w)
        prev = "add(%s)" % w
    for w in labels:
        s.pro("promote(%s)" % w, creator, [prev], w)
        prev = "promote(%s)" % w
    return prev


def finding_s29_seen_by_remover():
    # Regression case for the second round of the S-29 rule (D-19). S1 is the most senior admin, S2 and J duel.
    # S1 saw u (S2's add) and removed S2 citing it, so u is in the past of an accepted removal of S2 and stands
    # (example 2). J had not seen u; J's removal of S2 is the junior side of the duel with S2's remove(J), whose
    # senior event is rejected (attacked by S1's removal), so round 2 restores J's attack on events in the past of
    # S2's duel event, except on u, which an accepted removal of S2 had seen.
    s = Scn("finding-s29-seen-by-remover", "finding", "Three admins S1 > S2 > J: S1's removal of S2 cites u; S2 and J duel. u stands, S2's duel event is attacked, J's removal stands.")
    P = _s29_head(s, ["S2", "J"])
    s.add("u S2 adds U", "S2", [P], "U")
    s.rem("t S1 removes S2", "S1", ["u S2 adds U"], "S2")
    s.rem("s2 S2 removes J", "S2", ["u S2 adds U"], "J")
    s.rem("j J removes S2", "J", [P], "S2")
    s.expect = {"accepted": ["u S2 adds U", "t S1 removes S2", "j J removes S2"],
                "rejected": {"s2 S2 removes J": "attacked"},
                "members": ["S1", "J", "U"], "admins": ["S1", "J"], "conflicts": ["mutual_removal"]}
    return s


def finding_s29_senior_out():
    # Regression case for the second round of the S-29 rule (D-19). S2's duel event s2 is rejected for a reason that
    # is not an attack on S2: it cites v, an event of X, whom S1's removal rejects. S2 had also written u, which J
    # had not seen. Strong removal still applies: J's removal of S2 is accepted and u is attacked, because the
    # senior event is out of the duel anyway.
    s = Scn("finding-s29-senior-out", "finding", "S2's duel event cites a removed admin's event and is rejected for that; J's removal of S2 stands and S2's event u, unseen by J, is attacked (round 2).")
    P = _s29_head(s, ["S2", "J", "X"])
    s.rem("r S1 removes X", "S1", [P], "X")
    s.add("v X adds V", "X", [P], "V")
    s.add("u S2 adds U", "S2", [P], "U")
    s.rem("s2 S2 removes J", "S2", ["u S2 adds U", "v X adds V"], "J")
    s.rem("j J removes S2", "J", [P], "S2")
    s.expect = {"accepted": ["r S1 removes X", "j J removes S2"],
                "rejected": {"v X adds V": "attacked", "u S2 adds U": "attacked", "s2 S2 removes J": "parent_rejected"},
                "members": ["S1", "J"], "admins": ["S1", "J"], "conflicts": ["mutual_removal"]}
    return s


def finding_s29_demote_lagging():
    # Regression case for S-29 with demotes: B demotes C after writing add(Q); C, lagging, demotes B. B is the more
    # senior; C's demote does not attack the add(Q) in B's past.
    s = Scn("finding-s29-demote-lagging", "finding", "A (creator) with B and C: B writes add(Q) then demotes C; C, lagging, demotes B concurrently. B's demote stands and add(Q) is kept.")
    P = _s29_head(s, ["B", "C"], "A")
    s.add("add(Q) by B", "B", [P], "Q")
    s.dem("demote(C) by B", "B", ["add(Q) by B"], "C")
    s.dem("demote(B) by C", "C", [P], "B")
    s.expect = {"accepted": ["add(Q) by B", "demote(C) by B"],
                "rejected": {"demote(B) by C": "attacked"},
                "members": ["A", "B", "C", "Q"], "admins": ["A", "B"], "conflicts": ["mutual_removal"]}
    return s


def example_6b():
    s = base("example-6b", "The senior admin is the compromised one: X (creator) and J. J removes X; X backdates remove(J).", "X")
    s.add("add(J)", "X", ["create"], "J")
    s.pro("promote(J)", "X", ["add(J)"], "J")
    s.rem("remove(X) by J", "J", ["promote(J)"], "X")
    s.rem("remove(J) by X", "X", ["promote(J)"], "J")
    s.expect = {"accepted": ["remove(J) by X"], "rejected": {"remove(X) by J": "attacked"},
                "members": ["X"], "admins": ["X"], "conflicts": ["mutual_removal"]}
    return s


def example_7():
    s = base("example-7", "A removes B while B (not removed by anyone else) removes C, all concurrent.")
    s.add("add(B)", "A", ["create"], "B")
    s.add("add(C)", "A", ["add(B)"], "C")
    s.pro("promote(B)", "A", ["add(C)"], "B")
    s.pro("promote(C)", "A", ["promote(B)"], "C")
    s.rem("remove(B) by A", "A", ["promote(C)"], "B")
    s.rem("remove(C) by B", "B", ["promote(C)"], "C")
    s.expect = {"accepted": ["remove(B) by A"], "rejected": {"remove(C) by B": "attacked"},
                "members": ["A", "C"], "admins": ["A", "C"]}
    return s


def example_8():
    s = base("example-8", "A removes B, B removes C, C removes A, all concurrent (three admins; D a fourth admin).")
    s.add("add(B)", "A", ["create"], "B")
    s.add("add(C)", "A", ["add(B)"], "C")
    s.add("add(D)", "A", ["add(C)"], "D")
    s.pro("promote(B)", "A", ["add(D)"], "B")
    s.pro("promote(C)", "A", ["promote(B)"], "C")
    s.pro("promote(D)", "A", ["promote(C)"], "D")
    s.rem("remove(B) by A", "A", ["promote(D)"], "B")
    s.rem("remove(C) by B", "B", ["promote(D)"], "C")
    s.rem("remove(A) by C", "C", ["promote(D)"], "A")
    s.expect = {"rejected": {"remove(B) by A": "undecided", "remove(C) by B": "undecided", "remove(A) by C": "undecided"},
                "members": ["A", "B", "C", "D"], "admins": ["A", "B", "C", "D"], "conflicts": ["cycle"]}
    return s


def example_9():
    s = base("example-9", "Two admins leave at the same moment while they are the only two.")
    s.add("add(B)", "A", ["create"], "B")
    s.pro("promote(B)", "A", ["add(B)"], "B")
    s.lea("leave(A)", "A", ["promote(B)"])
    s.lea("leave(B)", "B", ["promote(B)"])
    # canonical order: both are class 2, the smaller event id is applied first and leaves; the other is kept
    first = min(s.ids["leave(A)"], s.ids["leave(B)"])
    stays = "B" if first == s.ids["leave(A)"] else "A"
    s.expect = {"accepted": ["leave(A)", "leave(B)"], "members": [stays], "admins": [stays],
                "conflicts": ["last_admin_kept"], "admins_count": 1}
    return s


def example_10():
    s = base("example-10", "The same log delivered in five random orders, with the child before its parent in one of them.")
    s.add("add(B)", "A", ["create"], "B")
    s.add("add(C)", "A", ["add(B)"], "C")
    s.pro("promote(B)", "A", ["add(C)"], "B")
    s.add("add(D) by B", "B", ["promote(B)"], "D")
    s.rem("remove(C) by A", "A", ["promote(B)"], "C")
    s.add("add(E) by B", "B", ["add(D) by B", "remove(C) by A"], "E")
    n, rng = len(s.events), Rng("example-10")
    s.arrivals = [list(range(n - 1, -1, -1))] + [rng.shuffle(list(range(n))) for _ in range(4)]
    s.expect = {"accepted": list(s.names), "rejected": {}, "members": ["A", "B", "D", "E"], "admins": ["A", "B"],
                "arrivals_equal_batch": True}
    return s


def example_11():
    s = base("example-11", "A promotes R, B, then C and removes R. R backdates promote(C). B and C then remove each other. Ranked in their own pasts, B is senior.")
    s.add("add(R)", "A", ["create"], "R")
    s.add("add(C)", "A", ["add(R)"], "C")
    s.pro("promote(R)", "A", ["add(C)"], "R")                     # |anc| = 3
    s.add("add(B)", "A", ["promote(R)"], "B")
    s.pro("promote(B)", "A", ["add(B)"], "B")                     # |anc| = 5
    s.pro("promote(C) by A", "A", ["promote(B)"], "C")            # |anc| = 6
    s.rem("remove(R)", "A", ["promote(C) by A"], "R")
    s.pro("promote(C) by R (backdated)", "R", ["promote(R)"], "C")  # |anc| = 4: shallower than promote(B)
    s.rem("remove(C) by B", "B", ["remove(R)"], "C")
    s.rem("remove(B) by C", "C", ["remove(R)"], "B")
    s.expect = {"accepted": ["remove(R)", "promote(C) by A", "remove(C) by B"],
                "rejected": {"promote(C) by R (backdated)": "attacked", "remove(B) by C": "attacked"},
                "members": ["A", "B"], "admins": ["A", "B"], "conflicts": ["mutual_removal"]}
    return s


# ---- local rules (section 3) ---------------------------------------------------------------------------
def local_rules():
    s = Scn("local-rules", "local_rules", "Each row of the section 3 table accepted and rejected; signature, group and ancestor rules.")
    s.create("create", "A")
    s.add("add(B)", "A", ["create"], "B")
    s.add("add(C)", "A", ["add(B)"], "C")
    s.pro("promote(C)", "A", ["add(C)"], "C")
    s.add("add(F)", "A", ["promote(C)"], "F")
    s.rem("remove(F)", "A", ["add(F)"], "F")       # F was a member and is gone: a valid `replaces` target
    t = ["remove(F)"]
    V = {n: ["accepted", None] for n in ("create", "add(B)", "add(C)", "promote(C)", "add(F)", "remove(F)")}
    bad = lambda name, reason: V.__setitem__(name, ["invalid", reason])
    ok = lambda name: V.__setitem__(name, ["accepted", None])
    # accepted
    s.add("ok add(D)", "A", t, "D"); ok("ok add(D)")
    s.add("ok add(G) replaces F", "A", t, "G", replaces=ID("F").node_id); ok("ok add(G) replaces F")
    s.pro("ok promote(B)", "A", t, "B"); ok("ok promote(B)")
    s.rem("ok remove(B)", "A", t, "B"); ok("ok remove(B)")
    s.dem("ok demote(C)", "A", t, "C"); ok("ok demote(C)")
    s.lea("ok leave(C)", "C", t); ok("ok leave(C)")
    # rejected by authority
    s.add("add by non-admin B", "B", t, "H"); bad("add by non-admin B", "author_not_admin")
    s.add("add of a current member", "A", t, "C"); bad("add of a current member", "add_already_member")
    s.add("add replaces a never-member", "A", t, "H", replaces=ID("Z").node_id); bad("add replaces a never-member", "replaces_invalid")
    s.add("add replaces a current member", "A", t, "H", replaces=ID("C").node_id); bad("add replaces a current member", "replaces_invalid")
    s.rem("remove by non-admin B", "B", t, "C"); bad("remove by non-admin B", "author_not_admin")
    s.rem("remove self", "A", t, "A"); bad("remove self", "remove_self")
    s.rem("remove a non-member", "A", t, "Z"); bad("remove a non-member", "target_not_member")
    s.pro("promote by non-admin B", "B", t, "C"); bad("promote by non-admin B", "author_not_admin")
    s.pro("promote an admin", "A", t, "C"); bad("promote an admin", "target_already_admin")
    s.pro("promote a non-member", "A", t, "Z"); bad("promote a non-member", "target_not_member")
    s.dem("demote by non-admin B", "B", t, "C"); bad("demote by non-admin B", "author_not_admin")
    s.dem("demote a non-admin", "A", t, "B"); bad("demote a non-admin", "target_not_admin")
    s.dem("demote a non-member", "A", t, "Z"); bad("demote a non-member", "target_not_admin")
    s.lea("leave by a former member F", "F", t); bad("leave by a former member F", "author_not_member")
    # rejected by structure, signature and group
    s.add("add by an unknown author Q", "Q", t, "H"); bad("add by an unknown author Q", "author_unknown")
    w = bytearray(R.build_wire(ID("A"), R.ADD, s.gid, [s.ids["remove(F)"]], identity=ID("H").public, replaces=ZERO32, label=b""))
    w[-1] ^= 1
    s.raw("flipped signature bit", bytes(w)); bad("flipped signature bit", "bad_signature")
    mk = lambda label: R.assemble_M(1, R.ADD, s.gid, ID("A").node_id, [s.ids["remove(F)"]], R.encode_body(R.ADD, identity=ID("H").public, replaces=ZERO32, label=label))
    M = mk(b"d1")
    s.raw("signature of another domain", M + ID("A").sign(b"pathweft/group-event/v2", M)); bad("signature of another domain", "bad_signature")
    M = mk(b"d2")
    s.raw("signature without domain prefix", M + R.ed25519_sign(ID("A").sign_seed, M)); bad("signature without domain prefix", "bad_signature")
    M = mk(b"d3")
    s.raw("signed by B but author A", M + ID("B").sign(R.DOMAIN_SIG, M)); bad("signed by B but author A", "bad_signature")
    M2 = R.assemble_M(1, R.ADD, hashlib.sha256(b"another group").digest(), ID("A").node_id, [s.ids["remove(F)"]],
                      R.encode_body(R.ADD, identity=ID("H").public, replaces=ZERO32, label=b""))
    s.raw("event of another group (group_id differs)", R.sign_M(ID("A"), M2)); bad("event of another group (group_id differs)", "wrong_group")
    other = R.build_wire(ID("A"), R.CREATE, ZERO32, [], name=b"Other group", channel=CHANNEL, creator_identity=ID("A").public, nonce=bytes(16))
    s.raw("create of another group", other); bad("create of another group", "wrong_group")
    s.add("child of an invalid event", "A", ["add by non-admin B"], "H"); bad("child of an invalid event", "parent_not_ok")
    # buffered, duplicate
    M3 = R.assemble_M(1, R.LEAVE, s.gid, ID("B").node_id, [hashlib.sha256(b"no such event").digest()], b"")
    s.raw("event with an unknown parent", R.sign_M(ID("B"), M3)); V["event with an unknown parent"] = ["buffered", "missing_ancestor"]
    s.raw("child of a buffered event", R.sign_M(ID("B"), R.assemble_M(1, R.LEAVE, s.gid, ID("B").node_id, [s.ids["event with an unknown parent"]], b"")))
    V["child of a buffered event"] = ["buffered", "missing_ancestor"]
    s.raw("duplicate of ok add(D)", s.events[s.names.index("ok add(D)")]); V["duplicate of ok add(D)"] = ["duplicate", "same_id"]
    # an event citing a valid parent that is in the set but whose own parent set mixes groups is covered by wrong_group
    s.expect = {"verdicts": V}
    return s


def local_rules_same_id():
    # The id covers M only (section 1). Section 10 (D-19, S-30): a copy whose id is already held by a copy whose
    # signature checked is a duplicate; a copy of an unknown id has its signature checked first and one that
    # fails is dropped and does not claim the id. So the genuine copy after a flipped-bit copy is accepted.
    s = Scn("local-rules-same-id", "local_rules", "Two copies of one M, the first with a flipped signature bit: the bad copy is dropped without claiming the id and the genuine copy is accepted (S-30).")
    s.create("create", "A")
    good = R.build_wire(ID("A"), R.ADD, s.gid, [s.ids["create"]], identity=ID("B").public, replaces=ZERO32, label=b"")
    bad = bytearray(good)
    bad[-1] ^= 1
    s.raw("add(B) with a flipped signature bit", bytes(bad))
    s.raw("add(B) genuine copy, same id", good)
    s.arrivals = [[0, 1, 2], [0, 2, 1], [2, 1, 0], [0, 1, 1, 2, 2]]
    s.expect = {"verdicts": {"create": ["accepted", None], "add(B) with a flipped signature bit": ["invalid", "bad_signature"],
                             "add(B) genuine copy, same id": ["accepted", None]},
                "same_id_accepted": ["add(B) genuine copy, same id"]}
    return s


def local_rules_same_id_reversed():
    # The other order: the genuine copy first; the later copy with a bad signature is a duplicate of the held event.
    s = Scn("local-rules-same-id-reversed", "local_rules", "Two copies of one M, the genuine one first: the later copy with a flipped signature bit is a duplicate of the held event.")
    s.create("create", "A")
    good = R.build_wire(ID("A"), R.ADD, s.gid, [s.ids["create"]], identity=ID("B").public, replaces=ZERO32, label=b"")
    bad = bytearray(good)
    bad[-1] ^= 1
    s.raw("add(B) genuine copy", good)
    s.raw("add(B) with a flipped signature bit, later", bytes(bad))
    s.arrivals = [[0, 1, 2], [0, 2, 1]]
    s.expect = {"verdicts": {"create": ["accepted", None], "add(B) genuine copy": ["accepted", None],
                             "add(B) with a flipped signature bit, later": ["duplicate", "same_id"]},
                "same_id_accepted": ["add(B) genuine copy"]}
    return s


def local_rules_bad_signature_only():
    # Every copy of an id fails its signature: the copies are dropped, the id is not held, and an event that
    # cites it waits for it (section 7 buffer), it is not judged.
    s = Scn("local-rules-bad-signature-only", "local_rules", "The only copy of add(B) has a flipped signature bit: it is dropped, the id is not held, and promote(B) citing it waits (buffered, missing ancestor).")
    s.create("create", "A")
    good = R.build_wire(ID("A"), R.ADD, s.gid, [s.ids["create"]], identity=ID("B").public, replaces=ZERO32, label=b"")
    bad = bytearray(good)
    bad[-1] ^= 1
    addb = s.raw("add(B) with a flipped signature bit", bytes(bad))
    s.ids["add(B)"] = addb
    s.pro("promote(B) citing it", "A", ["add(B)"], "B")
    s.arrivals = [[0, 1, 2], [2, 1, 0]]
    s.expect = {"verdicts": {"create": ["accepted", None], "add(B) with a flipped signature bit": ["invalid", "bad_signature"],
                             "promote(B) citing it": ["buffered", "missing_ancestor"]}}
    return s


def local_rules_mixed_order():
    # An Ed25519 half that is an honest point plus the order-2 point (0, -1): on the curve, not of small order,
    # but outside the prime-order subgroup. identity v2 names crypto_core_ed25519_is_valid_point, which refuses
    # it (decided D-20): the add is malformed (bad_identity).
    s = Scn("local-rules-mixed-order-identity", "local_rules", "An add whose identity has a mixed-order Ed25519 half (outside the prime-order subgroup): malformed, bad_identity (D-20).")
    s.create("create", "A")
    hp = R.point_decode(ID("H").s_pub)
    mixed = R.point_encode(R._add(hp, (0, R.Q - 1, 1, 0)))
    assert R.point_decode(mixed) is not None and not R.is_small_order(R.point_decode(mixed)) and not R.in_prime_subgroup(R.point_decode(mixed))
    s.ev("add(mixed-order identity)", "A", R.ADD, ["create"], identity=ID("H").x_pub + mixed, replaces=ZERO32, label=b"")
    s.expect = {"verdicts": {"create": ["accepted", None], "add(mixed-order identity)": ["malformed", "bad_identity"]}}
    return s


def local_rules_reason_order():
    # Reported reasons (D-20). The order never changes which events are accepted. (1) An author who is not a
    # member of S(e) is reported author_not_member for every type, not author_not_admin. (2) A rejected event
    # whose parent is rejected is parent_rejected even when an accepted event also attacks it.
    s = Scn("local-rules-reason-order", "local_rules", "Reason order: a removed member's add and remove are author_not_member; a backdated add(Y) citing a rejected add(X) is parent_rejected although remove(B) also attacks it.")
    s.create("create", "A")
    s.add("add(B)", "A", ["create"], "B")
    s.add("add(C)", "A", ["add(B)"], "C")
    s.pro("promote(B)", "A", ["add(C)"], "B")
    s.rem("remove(C)", "A", ["promote(B)"], "C")
    s.add("C adds D (C is no member)", "C", ["remove(C)"], "D")
    s.rem("C removes B (C is no member)", "C", ["remove(C)"], "B")
    s.lea("C leaves (C is no member)", "C", ["remove(C)"])
    s.pro("C promotes B again (C is no member)", "C", ["remove(C)"], "B")
    s.rem("remove(B)", "A", ["promote(B)"], "B")
    s.add("add(X) by B, backdated", "B", ["promote(B)"], "X")
    s.add("add(Y) by B citing add(X)", "B", ["add(X) by B, backdated"], "Y")
    s.expect = {"verdicts": {"create": ["accepted", None], "remove(C)": ["accepted", None],
                             "C adds D (C is no member)": ["invalid", "author_not_member"],
                             "C removes B (C is no member)": ["invalid", "author_not_member"],
                             "C leaves (C is no member)": ["invalid", "author_not_member"],
                             "C promotes B again (C is no member)": ["invalid", "author_not_member"],
                             "remove(B)": ["accepted", None],
                             "add(X) by B, backdated": ["rejected", "attacked"],
                             "add(Y) by B citing add(X)": ["rejected", "parent_rejected"]}}
    return s


def local_rules_self_demote_tie():
    # A mutual pair whose two events are by one person (D-20 report rule: "members" lists that person twice).
    # A (creator) and B are admins, so A may step down. A writes two concurrent demote(A) events with different
    # parents (identical parents would give the same event; the second cites an add by B, which A's demotes do not
    # attack). Each is a demote aimed at the author of the other,
    # so they form a mutual pair; both are ranked from the same create event, the ranks are equal, neither
    # attack survives: both are accepted, the second in canonical order is a no-op in the replay.
    s = Scn("local-rules-self-demote-tie", "local_rules", "A (creator) writes two concurrent demote(A) events, B is the second admin: a mutual pair of equal rank by one person, both accepted, mutual_removal members [A, A] and no senior event.")
    s.create("create", "A")
    s.add("add(B)", "A", ["create"], "B")
    s.pro("promote(B)", "A", ["add(B)"], "B")
    s.add("add(C) by B", "B", ["promote(B)"], "C")
    s.dem("demote(A) citing promote(B)", "A", ["promote(B)"], "A")
    s.dem("demote(A) citing add(C)", "A", ["add(C) by B"], "A")
    s.expect = {"verdicts": {"create": ["accepted", None], "demote(A) citing promote(B)": ["accepted", None],
                             "demote(A) citing add(C)": ["accepted", None]},
                "duel_reports": [{"members": ["A", "A"], "events": ["demote(A) citing add(C)", "demote(A) citing promote(B)"],
                                  "senior": []}],
                "final": {"members": ["A", "B", "C"], "admins": ["B"]}}
    return s


def local_rules_self_demote_ranks():
    # The same, with ranks that differ. P is the creator, A is promoted twice on two concurrent branches (two
    # promote(A) events by P with different parents; the second one is deeper because add(C) comes first).
    # A's two concurrent demote(A) events each cite one of the promotions, so rank(e, A) is taken from different
    # grants: (2, id) for the first and (3, id) for the second. The first is the senior event: its demote attacks
    # the second, the second never attacks the first, so the first is accepted and the second is rejected.
    s = Scn("local-rules-self-demote-ranks", "local_rules", "A is promoted twice on two concurrent branches; A's two concurrent demote(A) events cite different promotions, so their ranks differ: the shallower one is the senior event and wins.")
    s.create("create", "P")
    s.add("add(A)", "P", ["create"], "A")
    s.pro("promote(A) shallow", "P", ["add(A)"], "A")
    s.add("add(C)", "P", ["add(A)"], "C")
    s.pro("promote(A) deep", "P", ["add(C)"], "A")
    s.dem("demote(A) citing the shallow promotion", "A", ["promote(A) shallow"], "A")
    s.dem("demote(A) citing the deep promotion", "A", ["promote(A) deep"], "A")
    s.expect = {"verdicts": {"create": ["accepted", None], "promote(A) shallow": ["accepted", None],
                             "promote(A) deep": ["accepted", None],
                             "demote(A) citing the shallow promotion": ["accepted", None],
                             "demote(A) citing the deep promotion": ["rejected", "attacked"]},
                "duel_reports": [{"members": ["A", "A"],
                                  "events": ["demote(A) citing the deep promotion", "demote(A) citing the shallow promotion"],
                                  "senior": ["demote(A) citing the shallow promotion"]}],
                "final": {"members": ["A", "C", "P"], "admins": ["P"]}}
    return s


def local_rules_last_admin():
    s = Scn("local-rules-last-admin", "local_rules", "Last-admin rules: a sole admin cannot demote or leave; remove-self comes first.")
    s.create("create", "A")
    s.add("add(B)", "A", ["create"], "B")
    t = ["add(B)"]
    s.dem("demote the only admin", "A", t, "A")
    s.lea("leave as the only admin", "A", t)
    s.rem("remove self as the only admin", "A", t, "A")
    s.rem("remove the admin A by non-admin B", "B", t, "A")
    s.pro("ok promote(B)", "A", t, "B")
    s.expect = {"verdicts": {"create": ["accepted", None], "add(B)": ["accepted", None],
                             "demote the only admin": ["invalid", "last_admin"],
                             "leave as the only admin": ["invalid", "last_admin"],
                             "remove self as the only admin": ["invalid", "remove_self"],
                             "remove the admin A by non-admin B": ["invalid", "author_not_admin"],
                             "ok promote(B)": ["accepted", None]}}
    return s


def local_rules_full():
    s = Scn("local-rules-members-full", "local_rules", "|S| = 25: the 26th member is refused; after a removal an add is accepted.")
    s.create("create", "A")
    prev = "create"
    V = {"create": ["accepted", None]}
    for k in range(1, 25):
        name = "add(U%02d)" % k
        s.add(name, "A", [prev], "U%02d" % k, label=b"u%02d" % k)
        V[name] = ["accepted", None]
        prev = name
    s.add("add the 26th member", "A", [prev], "V26"); V["add the 26th member"] = ["invalid", "members_full"]
    s.rem("remove(U24)", "A", [prev], "U24"); V["remove(U24)"] = ["accepted", None]
    s.add("add(V26) after the removal", "A", ["remove(U24)"], "V26"); V["add(V26) after the removal"] = ["accepted", None]
    s.expect = {"verdicts": V}
    return s


# ---- malformed events (section 1) ----------------------------------------------------------------------
def malformed():
    s = Scn("malformed", "malformed", "One defect per malformed class, each re-signed after mutation; oversize and maximum-size events.")
    s.create("create", "A")
    s.add("add(B)", "A", ["create"], "B")
    cid, bid, gid = s.ids["create"], s.ids["add(B)"], s.gid
    A, B = ID("A"), ID("B")
    V = {"create": ["accepted", None], "add(B)": ["accepted", None]}

    def put(name, wire, reason, verdict="malformed"):
        s.raw(name, wire)
        V[name] = [verdict, reason]

    def M_(version, t, grp, author, parents, body):
        return R.assemble_M(version, t, grp, author, parents, body)

    add_body = R.encode_body(R.ADD, identity=ID("H").public, replaces=ZERO32, label=b"h")
    create_body = lambda **kw: R.encode_body(R.CREATE, **dict(dict(name=b"Group", channel=CHANNEL, creator_identity=A.public, nonce=bytes(16)), **kw))
    sign_as = lambda ident, M: R.sign_M(ident, M)
    ok_add = lambda **kw: M_(1, R.ADD, gid, A.node_id, [bid], R.encode_body(R.ADD, **dict(dict(identity=ID("H").public, replaces=ZERO32, label=b"h"), **kw)))
    ok_create = lambda **kw: M_(1, R.CREATE, ZERO32, A.node_id, [], create_body(**kw))
    leave_M = M_(1, R.LEAVE, gid, B.node_id, [bid], b"")

    put("too short (empty)", b"", "too_short")
    put("too short (130 bytes)", bytes(130), "too_short")
    put("oversize (521 bytes: a maximum-size add plus 5 bytes)", sign_as(A, M_(1, R.ADD, gid, A.node_id, sorted(hashlib.sha256(bytes([k])).digest() for k in range(8)), R.encode_body(R.ADD, identity=ID("H").public, replaces=ZERO32, label=b"x" * 32) + bytes(5))), "oversize")
    put("oversize (4000 bytes)", bytes(4000), "oversize")
    put("max size add (516 bytes, 8 parents, 32-byte label)", sign_as(A, M_(1, R.ADD, gid, A.node_id, sorted(hashlib.sha256(bytes([k])).digest() for k in range(8)), R.encode_body(R.ADD, identity=ID("H").public, replaces=ZERO32, label=b"x" * 32))), "missing_ancestor", "buffered")
    put("version 0", sign_as(A, M_(0, R.ADD, gid, A.node_id, [bid], add_body)), "bad_version")
    put("version 2", sign_as(A, M_(2, R.ADD, gid, A.node_id, [bid], add_body)), "bad_version")
    put("type 0", sign_as(A, M_(1, 0, gid, A.node_id, [bid], b"")), "bad_type")
    put("type 7", sign_as(A, M_(1, 7, gid, A.node_id, [bid], b"")), "bad_type")
    nine = sorted(hashlib.sha256(bytes([k, 1])).digest() for k in range(9))
    put("9 parents", sign_as(B, M_(1, R.LEAVE, gid, B.node_id, nine, b"")), "too_many_parents")
    put("create with a parent", sign_as(A, M_(1, R.CREATE, ZERO32, A.node_id, [bid], create_body())), "create_with_parents")
    put("add with 0 parents", sign_as(A, M_(1, R.ADD, gid, A.node_id, [], add_body)), "no_parents")
    put("leave with 0 parents", sign_as(B, M_(1, R.LEAVE, gid, B.node_id, [], b"")), "no_parents")
    put("parents cut short (3 announced, 2 present)", sign_as(B, R.assemble_M(1, R.LEAVE, gid, B.node_id, [cid, bid], b"")[:66] + bytes([3]) + cid + bid), "bad_length")
    put("remove target 31 bytes", sign_as(A, M_(1, R.REMOVE, gid, A.node_id, [bid], B.node_id[:31])), "bad_length")
    put("add body cut before the label", sign_as(A, M_(1, R.ADD, gid, A.node_id, [bid], ID("H").public + ZERO32 + bytes([5]) + b"ab")), "bad_length")
    put("create body cut inside the name", sign_as(A, M_(1, R.CREATE, ZERO32, A.node_id, [], bytes([10]) + b"abc")), "bad_length")
    lo, hi = (cid, bid) if cid < bid else (bid, cid)
    put("parents descending", sign_as(B, M_(1, R.LEAVE, gid, B.node_id, [hi, lo], b"")), "parents_unsorted")
    put("parents duplicated", sign_as(B, M_(1, R.LEAVE, gid, B.node_id, [bid, bid], b"")), "parents_unsorted")
    put("create with a non-zero group_id", sign_as(A, M_(1, R.CREATE, gid, A.node_id, [], create_body())), "create_group_id")
    put("name length 0", sign_as(A, M_(1, R.CREATE, ZERO32, A.node_id, [], bytes([0]) + bytes([len(CHANNEL)]) + CHANNEL + A.public + bytes(16))), "bad_name_length")
    put("name length 49", sign_as(A, M_(1, R.CREATE, ZERO32, A.node_id, [], bytes([49]) + b"n" * 49 + bytes([len(CHANNEL)]) + CHANNEL + A.public + bytes(16))), "bad_name_length")
    put("channel length 0", sign_as(A, M_(1, R.CREATE, ZERO32, A.node_id, [], bytes([5]) + b"Group" + bytes([0]) + A.public + bytes(16))), "bad_channel_length")
    long_ch = b"a" * 65
    put("channel length 65", sign_as(A, M_(1, R.CREATE, ZERO32, A.node_id, [], bytes([5]) + b"Group" + bytes([65]) + long_ch + A.public + bytes(16))), "bad_channel_length")
    put("label length 33", sign_as(A, M_(1, R.ADD, gid, A.node_id, [bid], ID("H").public + ZERO32 + bytes([33]) + b"x" * 33)), "bad_label_length")
    put("trailing byte after an add", sign_as(A, ok_add() + b"\x00"), "trailing_bytes")
    put("trailing byte after a create", sign_as(A, ok_create() + b"\x00"), "trailing_bytes")
    put("trailing byte after a leave", sign_as(B, leave_M + b"\x00"), "trailing_bytes")
    put("remove target 33 bytes", sign_as(A, M_(1, R.REMOVE, gid, A.node_id, [bid], B.node_id + b"\x00")), "trailing_bytes")
    for nm, nb in (("name with a control byte 0x1f", b"Gr\x1fup"), ("name with 0x7f", b"Gr\x7fup"), ("name with a non-ASCII byte", b"Gr\xc3\xa9up"),
                   ("name with a leading space", b" Group"), ("name with a trailing space", b"Group "), ("name with a doubled space", b"Gro  up")):
        put(nm, sign_as(A, ok_create(name=nb)), "bad_name")
    for nm, cb in (("channel with a capital", b"Org.example"), ("channel with an empty segment", b"org..example"), ("channel with a trailing dot", b"org.example."),
                   ("channel segment starting with a digit", b"org.1example"), ("channel segment starting with an underscore", b"org._example"),
                   ("channel with a hyphen", b"org.my-app"), ("channel with a non-ASCII byte", b"org.caf\xc3\xa9")):
        put(nm, sign_as(A, ok_create(channel=cb)), "bad_channel")
    # invalid identities: both in create and in add
    pt_identity = (1).to_bytes(32, "little")            # the identity point (small order)
    pt_order2 = (R.Q - 1).to_bytes(32, "little")        # (0, -1), order 2
    noncanon = (R.Q + 1).to_bytes(32, "little")         # y = 1 + p
    offcurve = next(y.to_bytes(32, "little") for y in range(2, 100) if R.point_decode(y.to_bytes(32, "little")) is None)
    xh = ID("H").x_pub
    for nm, ident in (("identity with a zero X25519 half", ZERO32 + ID("H").s_pub), ("identity with a zero Ed25519 half", xh + ZERO32),
                      ("identity with a small-order point (identity)", xh + pt_identity), ("identity with a small-order point (order 2)", xh + pt_order2),
                      ("identity with a non-canonical y", xh + noncanon), ("identity with an off-curve y", xh + offcurve),
                      ("identity 63 bytes + 1 flipped to leave the curve", xh + bytes([ID("H").s_pub[0] ^ 1]) + ID("H").s_pub[1:])):
        if nm.endswith("leave the curve") and R.point_decode(ident[32:]) is not None:
            continue          # that flip happened to give another valid point; skip the vector
        put("add " + nm, sign_as(A, ok_add(identity=ident)), "bad_identity")
    put("create with a zero Ed25519 half", sign_as(A, M_(1, R.CREATE, ZERO32, A.node_id, [], create_body(creator_identity=xh + ZERO32))), "bad_identity")
    for nm, lb in (("label with a space", b"a b"), ("label with a dot", b"a.b"), ("label with a non-ASCII byte", b"caf\xc3\xa9"), ("label with a slash", b"a/b")):
        put(nm, sign_as(A, ok_add(label=lb)), "bad_label")
    put("create author is not the node id of its identity", sign_as(A, M_(1, R.CREATE, ZERO32, B.node_id, [], create_body())), "create_author_mismatch")
    put("valid label alphabet (A-Za-z0-9_-)", sign_as(A, ok_add(label=b"Az09_-")), None, "accepted")
    put("valid empty label", sign_as(A, ok_add(identity=ID("J").public, label=b"")), None, "accepted")
    s.expect = {"verdicts": V}
    return s


# ---- caps (section 1, validity rules) --------------------------------------------------------------------
def cap_author():
    s = Scn("cap-author-255", "cap", "An author with 255 events in its past cannot write a 256th; a child of the refused event is refused too.")
    s.create("e1 create", "A")
    prev, V = "e1 create", {"e1 create": ["accepted", None]}
    for n in range(2, 256):
        if n % 2 == 0:
            name = "e%d add(U01)" % n
            s.add(name, "A", [prev], "U01")
        else:
            name = "e%d remove(U01)" % n
            s.rem(name, "A", [prev], "U01")
        prev = name
    V["e255 remove(U01)"] = ["accepted", None]
    s.add("e256 add(U01)", "A", [prev], "U01"); V["e256 add(U01)"] = ["invalid", "author_cap"]
    s.rem("e257 child of the refused event", "A", ["e256 add(U01)"], "U01"); V["e257 child of the refused event"] = ["invalid", "parent_not_ok"]
    s.expect = {"verdicts": V}
    return s


def cap_log():
    s = Scn("cap-log-992-1024", "cap", "Positions 993 to 1024 are reserved for remove, demote and leave; an event with 1024 events in its past is refused.")
    admins = ["B", "C", "D", "E"]
    members = ["U%02d" % k for k in range(1, 20)]
    s.create("e1 create", "A")
    prev = "e1 create"
    n = 1

    def nxt(name):
        nonlocal prev, n
        prev, n = name, n + 1

    for w in admins + members:
        s.add("e%d add(%s)" % (n + 1, w), "A", [prev], w, label=b"")
        nxt("e%d add(%s)" % (n + 1, w))
    for w in admins + members:
        s.pro("e%d promote(%s)" % (n + 1, w), "A", [prev], w)
        nxt("e%d promote(%s)" % (n + 1, w))
    assert n == 47
    k = 0
    while n < 992:
        by = admins[k % 4]
        if k % 2 == 0:
            s.dem("e%d demote(U19)" % (n + 1), by, [prev], "U19")
            nxt("e%d demote(U19)" % (n + 1))
        else:
            s.pro("e%d promote(U19)" % (n + 1), by, [prev], "U19")
            nxt("e%d promote(U19)" % (n + 1))
        k += 1
    assert n == 992
    tip = prev
    V = {tip: ["accepted", None]}
    s.add("t1 add(Z) at position 993", "A", [tip], "Z"); V["t1 add(Z) at position 993"] = ["invalid", "log_reserve"]
    s.pro("t2 promote(U19) at position 993", "A", [tip], "U19"); V["t2 promote(U19) at position 993"] = ["invalid", "log_reserve"]
    for w in members[:18]:
        s.dem("e%d demote(%s)" % (n + 1, w), "A", [prev], w)
        nxt("e%d demote(%s)" % (n + 1, w))
    for w in members[:14]:
        s.rem("e%d remove(%s)" % (n + 1, w), "A", [prev], w)
        nxt("e%d remove(%s)" % (n + 1, w))
    assert n == 1024
    V[[nm for nm in s.names if nm.startswith("e993 ")][0]] = ["accepted", None]    # first reserved position
    V[prev] = ["accepted", None]                        # position 1024
    s.rem("t3 remove(U15) with 1024 events in its past", "A", [prev], "U15")
    V["t3 remove(U15) with 1024 events in its past"] = ["invalid", "log_full"]
    s.expect = {"verdicts": V}
    return s


# ---- random DAGs ---------------------------------------------------------------------------------------
ACTORS = ["A", "B", "C", "D", "E", "F", "G", "H"]


def random_dag(k, duel=False):
    """duel=True: a duel-heavy variant (more removes and demotes, little syncing, more events), so that the
    mutual pairs of section 4.1 and the two-round rule are exercised often (property (iv))."""
    rng = Rng(("dag-duel-%d" if duel else "dag-%d") % k)
    n_actors = 4 + rng.below(5)
    labels = ACTORS[:n_actors]
    n_target = (22 + rng.below(13)) if duel else 12 + rng.below(13)
    sync_pct = [5, 10, 20][k % 3] if duel else [10, 25, 40][k % 3]
    s = Scn(("random-duel-%02d" if duel else "random-%02d") % k, "random", "Random %sDAG: %d actors, about %d events, sync %d%%." % ("duel-heavy " if duel else "", n_actors, n_target, sync_pct))
    cw = R.build_wire(ID("A"), R.CREATE, ZERO32, [], name=b"Random group %d" % k, channel=CHANNEL, creator_identity=ID("A").public,
                      nonce=hashlib.sha256(PREFIX + b"nonce/random/%d" % k).digest()[:16])
    cev = R.decode(cw)
    gid = cev.id
    held, order = {cev.id: cev}, [cev]
    views = {l: set() for l in labels}
    views["A"].add(cev.id)
    for _ in range(n_target * 8):
        if len(order) >= n_target:
            break
        a = rng.choice(labels)
        if not views[a]:
            b = rng.choice([l for l in labels if views[l]])
            views[a] = set(views[b])
            continue
        if rng.below(100) < sync_pct:
            b = rng.choice([l for l in labels if views[l]])
            views[a] |= views[b]
        view = {i: held[i] for i in views[a]}
        res = R.resolve(view, gid)
        me = ID(a).node_id
        if me not in res.members:
            continue
        is_admin = res.members[me]
        acc = sorted(res.acc)
        children = {p for i in acc for p in held[i].parents}
        tips = [i for i in acc if i not in children]
        parents = tips[:8]
        if is_admin and len(acc) > 2 and rng.below(100) < 12:
            parents = [rng.choice(acc)]                     # backdated: cite one old accepted event only
        non_members = [l for l in labels if ID(l).node_id not in res.members]
        others = [m for m in sorted(res.members) if m != me]
        roll = rng.below(100)
        wire = None
        if is_admin and duel and rng.below(100) < 55:
            roll = 40 if rng.below(100) < 60 else 80          # a remove or a demote
        if is_admin:
            if roll < 30 and non_members:
                wire = R.build_wire(ID(a), R.ADD, gid, parents, identity=ID(rng.choice(non_members)).public, replaces=ZERO32, label=b"")
            elif roll < 50 and others:
                wire = R.build_wire(ID(a), R.REMOVE, gid, parents, target=rng.choice(others))
            elif roll < 70:
                cand = [m for m in sorted(res.members) if not res.members[m]]
                if cand:
                    wire = R.build_wire(ID(a), R.PROMOTE, gid, parents, target=rng.choice(cand))
            elif roll < 85:
                cand = [m for m in sorted(res.members) if res.members[m]]
                wire = R.build_wire(ID(a), R.DEMOTE, gid, parents, target=rng.choice(cand))
            elif roll < 92:
                wire = R.build_wire(ID(a), R.LEAVE, gid, parents)
            elif others:
                wire = R.build_wire(ID(a), R.PROMOTE, gid, parents, target=rng.choice(others))   # may be invalid
        else:
            if roll < 15:
                wire = R.build_wire(ID(a), R.LEAVE, gid, parents)
            elif roll < 40 and others:
                wire = R.build_wire(ID(a), R.REMOVE, gid, parents, target=rng.choice(others))   # invalid: not an admin
            elif roll < 55 and non_members:
                wire = R.build_wire(ID(a), R.ADD, gid, parents, identity=ID(rng.choice(non_members)).public, replaces=ZERO32, label=b"")
        if wire is None:
            continue
        ev = R.decode(wire)
        if ev.id in held:
            continue
        held[ev.id] = ev
        order.append(ev)
        views[a].add(ev.id)
    # the stored list: generation order for even k, a shuffle for odd k; one event withheld when k % 10 == 7
    stored = list(order)
    if k % 2 == 1:
        rng.shuffle(stored)
    if k % 10 == 7 and len(stored) > 4:
        drop = rng.choice([e for e in stored if e.type != R.CREATE])
        stored = [e for e in stored if e is not drop]
    for n, e in enumerate(stored):
        s.raw("e%d %s by %s" % (n, R.TYPE_NAME[e.type], {ID(l).node_id: l for l in labels}[e.author]), e.wire)
    s.gid = gid
    gen = {e.id: i for i, e in enumerate(stored)}
    gen_order = [gen[e.id] for e in order if e.id in gen]
    n = len(stored)
    dup = []
    for i in rng.shuffle(list(range(n))):
        dup.append(i)
        if rng.below(100) < 30:
            dup.append(i)
    s.arrivals = [gen_order, list(reversed(gen_order)), rng.shuffle(list(range(n))), dup]
    return s


def build_all(n_random=60, n_duel=40):
    scn = [example_1(), example_2(), example_3(), example_4(), example_5(), example_6(), finding_6_stale(), finding_stale_honest(), finding_s29_seen_by_remover(), finding_s29_senior_out(), finding_s29_demote_lagging(), example_6b(), example_7(),
           example_8(), example_9(), example_10(), example_11(), local_rules(), local_rules_same_id(), local_rules_same_id_reversed(), local_rules_bad_signature_only(), local_rules_mixed_order(), local_rules_reason_order(), local_rules_self_demote_tie(), local_rules_self_demote_ranks(), local_rules_last_admin(),
           local_rules_full(), malformed(), cap_author(), cap_log()]
    scn += [random_dag(k) for k in range(n_random)]
    scn += [random_dag(k, duel=True) for k in range(n_duel)]
    return scn


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "docs",
                                                              "groups-membership-transcript-input.json")
    scenarios = build_all()
    idents = [{"label": l, "node_id": ID(l).node_id.hex(), "public_identity": ID(l).public.hex()} for l in sorted(_IDS)]
    data = {"format": R.IN_FORMAT, "identities": idents, "scenarios": [s.json() for s in scenarios]}
    with open(out, "w") as f:
        f.write(R.dumps(data))
    print("wrote %s: %d scenarios, %d events" % (os.path.normpath(out), len(scenarios), sum(len(s.events) for s in scenarios)))


if __name__ == "__main__":
    main()
