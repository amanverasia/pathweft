#!/usr/bin/env python3
"""Independent Python reference for the private group membership log
(docs/groups-membership-spec.md, version 1, sections 1, 3, 4, 9 and 10 as changed by owner decision D-19 on
4 December 2026: the two-round attack rule of 4.1 and 4.2 (S-29) and the intake rule of section 10 (S-30);
test plan section 11 item 9).
Standard library only. Written from the spec text alone; it extends the pure-Python Ed25519 of
scripts/identity_v2_reference.py with signing and verification.

Usage
  python3 scripts/group_membership_reference.py --self-test [INPUT_JSON]
  python3 scripts/group_membership_reference.py [INPUT_JSON [OUTPUT_JSON]]
      defaults: docs/groups-membership-transcript-input.json -> docs/groups-membership-transcript-output.json

The input is made by scripts/group_membership_transcript_inputs.py. Both files are JSON written with
sorted keys, compact separators (",", ":"), ASCII only, lowercase hex, no floats, and one final "\\n".

=== INPUT LAYOUT (format "pathweft-group-membership-transcript-input/1") ==============================
  {"format": str,
   "identities": [{"label": str, "node_id": hex64, "public_identity": hex128}],   # test identities;
        # seed = SHA-256("pathweft/group-membership-transcript/identity/" || label); the seeds are
        # not stored; a second implementation does not need them (it only verifies)
   "scenarios": [{
       "name": str, "kind": str,          # kind: example | finding | random | malformed | local_rules | cap
       "note": str,
       "group_id": hex64,                 # the group the node holds (the event_id of its create event)
       "events": [hex wire, ...],         # one structurally arbitrary byte string per entry
       "names": [str, ...],               # same length as events; human labels, ignored by RESOLVE
       "arrivals": [[int, ...], ...],     # optional; each list holds indexes into "events" (may repeat,
                                          # may start with children before parents); see below
       "expect": {...}                    # optional; used only by --self-test (see the generator)
   }]}

=== OUTPUT LAYOUT (format "pathweft-group-membership-transcript-output/1") ============================
  {"format": str,
   "scenarios": [{
      "name": str,
      "group_id": hex64,
      "events": [{"index": int, "id": hex64|null, "verdict": str, "reason": str|null}, ...],
                  # one entry per input event, in input order
      "canonical_order": [hex64, ...],     # the accepted events in canonical order (section 4.3)
      "members": [hex64, ...],             # node ids of the final members, ascending bytewise
      "admins": [hex64, ...],              # node ids of the final admins, ascending bytewise
      "reports": {...},                    # section 9 reports, see REPORTS below
      "arrivals": [{"acc_digest": hex64, "members_digest": hex64, "n_accepted": int}, ...]
                  # one entry per input arrival list; the state of a node that received exactly those
                  # events one at a time with an unbounded buffer (the section 7 buffer limits are out of scope)
   }]}
  acc_digest     = SHA-256(concatenation of the raw 32-byte ids of the accepted events, ascending bytewise)
  members_digest = SHA-256(concatenation, ascending by node id, of node_id (32) || role (1 byte, 1 = admin, 0 = member))

VERDICTS (per input event)
  malformed  strict decoding failed (section 1); the event is dropped: id is null. reason = a MALFORMED code.
  duplicate  same event id as an earlier input entry; reason "same_id"; id is set. Section 10 (D-19): the id is held
             only by a copy whose signature checked. So an entry is a duplicate when its bytes appeared in an
             earlier entry, or when another copy of the id claimed it (signature checked) before it; a copy whose
             signature fails does not claim the id (verdict invalid, bad_signature), also when the genuine copy
             comes later, which is then accepted. If every copy of an id fails, none is held and an event that
             cites the id is buffered (missing_ancestor, listed in log_gap).
  buffered   decodable but some ancestor is not held (section 7 buffer); reason "missing_ancestor". An event is
             judged only when its whole ancestry is held, so this takes precedence over every INVALID code,
             including wrong_group (a foreign event with a missing parent is buffered, not invalid).
  invalid    held and decodable but not locally ok (section 3); reason = an INVALID code.
  rejected   locally ok but outside the accepted set (section 4.2, evaluated in two rounds when a mutual pair has
             a senior event); reason = attacked | parent_rejected | undecided, judged against the final (round 2)
             attack relation.
  accepted   in the accepted set; reason null.

MALFORMED codes. decode() is a sequential procedure; the first step that fails gives the reason:
   1 too_short            fewer than 131 bytes (67 header + 64 signature)
   2 oversize             more than 520 bytes (MAX_EVENT_WIRE)
   3 bad_version          version byte is not 1
   4 bad_type             type byte is not 1..6
   5 too_many_parents     n_parents > 8
   6 create_with_parents  create with n_parents != 0;  no_parents  non-create with n_parents == 0
   7 bad_length           the bytes of M end before the n_parents parent ids do
   8 parents_unsorted     parents not strictly ascending bytewise (duplicates included)
   9 create_group_id      create whose group_id field is not 32 zero bytes
  10 body framing, in field order (body = the bytes of M after the parents):
       create: no byte for name_len -> bad_length; name_len outside 1..48 -> bad_name_length; fewer than
         name_len + 1 further bytes (name and channel_len) -> bad_length; channel_len outside 1..64 ->
         bad_channel_length; fewer than channel_len + 80 further bytes (channel, identity 64, nonce 16) ->
         bad_length; any byte left over -> trailing_bytes
       add: fewer than 97 bytes (identity 64, replaces 32, label_len 1) -> bad_length; label_len > 32 ->
         bad_label_length; fewer than label_len further bytes -> bad_length; bytes left over -> trailing_bytes
       remove, promote, demote: fewer than 32 bytes -> bad_length; more -> trailing_bytes
       leave: any byte -> trailing_bytes
  11 content, in this order:
       create: bad_name (a byte outside 0x20..0x7E, or a leading, trailing or doubled space); bad_channel
         (not an AppChannel: 1..64 bytes, dot-separated, every segment starts with a-z and continues with
         a-z 0-9 _ , from docs/app-interface.md); bad_identity (creator_identity fails identity_valid);
         create_author_mismatch (author is not the node id of creator_identity)
       add: bad_identity (identity fails identity_valid); bad_label (a byte outside A-Za-z0-9_-)
  identity_valid: 64 bytes, both halves non-zero, the Ed25519 half decodes (y < 2^255 - 19, on the curve,
  not x = 0 with the sign bit set), is not of small order and lies in the prime-order subgroup
  (crypto_core_ed25519_is_valid_point checks all three; decided D-20, section 1 and identity v2). The subgroup
  test is a switch (REQUIRE_PRIME_ORDER_SUBGROUP, default on); an identity with a mixed-order Ed25519 half is
  malformed (bad_identity), see scenario local-rules-mixed-order-identity.

INVALID codes (section 3; first that applies, in this order)
  wrong_group          create whose id is not the node's group_id, or non-create whose group_id field differs
                       (the node knows its group_id; it comes with the scenario)
  parent_not_ok        a parent is held but is not locally ok
  author_unknown       the author's public identity is not in any ancestor (create creator or add identity)
  bad_signature        the signature does not verify under the author's identity (any other domain fails too);
                       the copy is dropped and does not claim its id (section 10)
  log_full             |anc(e)| + 1 > 1024
  author_cap           the author already has 255 events in anc(e)
  log_reserve          |anc(e)| >= 992 and the type is not remove, demote or leave
  author_not_member    the author is not in S(e); checked for every type before author_not_admin (D-20)
  author_not_admin     the type needs an admin author (add, remove, promote, demote)
  add_already_member   add: the new node id is in S(e)
  members_full         add: |S(e)| >= 25
  replaces_invalid     add: replaces is non-zero and not (ever a member in anc(e) and absent from S(e))
  target_not_member    remove or promote: target not in S(e)
  remove_self          remove: target is the author
  target_already_admin promote: target is an admin
  target_not_admin     demote: target is not an admin
  last_admin           remove, demote or leave that needs at least 2 admins in S(e) and finds fewer

REPORTS ("reports" in the output; every key is always present; every list is deterministic)
  member_added   [{"event","introduced_by","member"}]  applied create (the creator) and add effects, canonical replay order
  member_removed [{"event","by","member","reason"}]    applied remove ("removed") and leave ("left"), replay order
  role_changed   [{"event","by","member","from","to"}] applied promote (member->admin) and demote, replay order
  conflict       [{"events":[hex...],"kind":str, ...}]  sorted by (kind, events); extra keys only where stated
       author_fork     one entry per author (D-20): {"events":[sorted ids of that author's locally ok events that
                       are concurrent with another locally ok event of theirs],"kind":"author_fork","member":hex}
       mutual_removal  one entry per unordered pair of people (D-20): {"events":[sorted ids of every event in a
                       mutual pair (4.1) between them],"kind":"mutual_removal","members":[hex,hex] sorted,
                       "senior":[sorted ids of those events that were the senior event of at least one of those
                       pairs]}; two concurrent demote(self) events of one admin form a pair of equal rank
                       ("members" lists that person twice, "senior" is empty)
       cycle           one entry listing every event whose reason is "undecided" (none if there are none)
       last_admin_kept one entry per applied-order no-op caused by the last-admin guard: events = [the event]
       member_cap      one entry per add that became a no-op in the replay, because the member was already
                       present or the group was full (literal 4.3): events = [the event]
  rejected_event [{"event","reason"}]  every invalid and rejected event, ascending by id
  log_full       [{"event","reason"}]  invalid events with reason log_full, author_cap or log_reserve, ascending by id
  log_gap        [] or [{"missing":[hex...]}]  parent ids referenced by held events that are not held, ascending
  Not producible from a set of events alone, so not reported here: retroactive, invited, key_changed_pending,
  member_verified, and member_removed with reason "conflict" (needs the earlier state to compare with).
"""
import hashlib, heapq, json, os, sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import identity_v2_reference as idv2  # noqa: E402  (HKDF, X25519, Ed25519 public key; RFC checks)

# ======================================================================================================
# Constants of section 1
# ======================================================================================================
DOMAIN_SIG = b"pathweft/group-event/v1"
DOMAIN_ID = b"pathweft/group-event-id/v1"
MAX_MEMBERS, MAX_PARENTS, MAX_EVENT_WIRE, MAX_EVENTS = 25, 8, 520, 1024
MAX_PER_AUTHOR, RESERVE_FROM = 255, 992          # 255 events per author in anc(e); positions 992.. reserved
CREATE, ADD, REMOVE, PROMOTE, DEMOTE, LEAVE = 1, 2, 3, 4, 5, 6
TYPE_NAME = {1: "create", 2: "add", 3: "remove", 4: "promote", 5: "demote", 6: "leave"}
CLASS = {CREATE: 0, ADD: 1, PROMOTE: 1, LEAVE: 2, DEMOTE: 3, REMOVE: 3}   # section 4.3
ZERO32 = bytes(32)
OUT_FORMAT = "pathweft-group-membership-transcript-output/1"
IN_FORMAT = "pathweft-group-membership-transcript-input/1"

# Decided D-20 (section 1, identity v2): the Ed25519 half must pass crypto_core_ed25519_is_valid_point, that is a
# canonical on-curve point that is not of small order and lies in the prime-order subgroup. Scenario
# "local-rules-mixed-order-identity" holds the vector that tells this from the weaker reading (switch to False).
REQUIRE_PRIME_ORDER_SUBGROUP = True

# ======================================================================================================
# Ed25519: points, signing, verification (RFC 8032), on top of identity_v2_reference
# ======================================================================================================
Q = idv2.Q
D = idv2.D
G = idv2.G
L = 2**252 + 27742317777372353535851937790883648493
_I = pow(2, (Q - 1) // 4, Q)
_IDENT = (0, 1, 1, 0)
_add = idv2._add


def point_decode(b):
    """RFC 8032 5.1.3 decoding; None for a non-canonical y, a non-square x^2, or x = 0 with the sign bit set."""
    if len(b) != 32:
        return None
    y = int.from_bytes(b, "little")
    sign = y >> 255
    y &= (1 << 255) - 1
    if y >= Q:
        return None
    x2 = (y * y - 1) * pow(D * y * y + 1, Q - 2, Q) % Q
    x = pow(x2, (Q + 3) // 8, Q)
    if (x * x - x2) % Q:
        x = x * _I % Q
    if (x * x - x2) % Q:
        return None
    if x == 0 and sign:
        return None
    if x & 1 != sign:
        x = Q - x
    return (x, y, 1, x * y % Q)


def point_encode(p):
    zi = pow(p[2], Q - 2, Q)
    x, y = p[0] * zi % Q, p[1] * zi % Q
    return (y | ((x & 1) << 255)).to_bytes(32, "little")


def _is_identity(p):
    return p[0] % Q == 0 and (p[1] - p[2]) % Q == 0


def _mul(s, p):
    r = _IDENT
    while s:
        if s & 1:
            r = _add(r, p)
        p = _add(p, p)
        s >>= 1
    return r


def is_small_order(p):
    for _ in range(3):
        p = _add(p, p)
    return _is_identity(p)


def in_prime_subgroup(p):
    return _is_identity(_mul(L, p))


def _window_table(p):
    t = [_IDENT, p]
    for _ in range(14):
        t.append(_add(t[-1], p))
    return t


_BASE = None
_PUB_TABLES = {}


def _base_tables():
    global _BASE
    if _BASE is None:
        tabs, p = [], G
        for _ in range(64):
            tabs.append(_window_table(p))
            for _ in range(4):
                p = _add(p, p)
        _BASE = tabs
    return _BASE


def _mul_base(s):
    tabs, r = _base_tables(), _IDENT
    for i in range(64):
        j = (s >> (4 * i)) & 15
        if j:
            r = _add(r, tabs[i][j])
    return r


def _mul_var(s, p):
    t, r = _window_table(p), _IDENT
    for i in range(63, -1, -1):
        for _ in range(4):
            r = _add(r, r)
        j = (s >> (4 * i)) & 15
        if j:
            r = _add(r, t[j])
    return r


def _clamp(h32):
    a = bytearray(h32)
    a[0] &= 248
    a[31] &= 127
    a[31] |= 64
    return int.from_bytes(a, "little")


def ed25519_public(seed):
    return point_encode(_mul_base(_clamp(hashlib.sha512(seed).digest()[:32])))


def ed25519_sign(seed, msg):
    h = hashlib.sha512(seed).digest()
    a = _clamp(h[:32])
    pub = point_encode(_mul_base(a))
    r = int.from_bytes(hashlib.sha512(h[32:] + msg).digest(), "little") % L
    rb = point_encode(_mul_base(r))
    k = int.from_bytes(hashlib.sha512(rb + pub + msg).digest(), "little") % L
    return rb + ((r + k * a) % L).to_bytes(32, "little")


_VERIFY_CACHE = {}


def ed25519_verify(pub, msg, sig):
    """Strict verification as in libsodium: S < L, R and the public key not of small order, and
    [S]B - [k]A must encode to exactly the bytes of R."""
    key = (bytes(pub), bytes(sig), hashlib.sha256(msg).digest())
    hit = _VERIFY_CACHE.get(key)
    if hit is not None:
        return hit
    ok = _verify(pub, msg, sig)
    _VERIFY_CACHE[key] = ok
    return ok


def _verify(pub, msg, sig):
    if len(pub) != 32 or len(sig) != 64:
        return False
    s = int.from_bytes(sig[32:], "little")
    if s >= L:
        return False
    a_pt = point_decode(pub)
    if a_pt is None or is_small_order(a_pt):
        return False
    r_pt = point_decode(sig[:32])
    if r_pt is None or is_small_order(r_pt):
        return False
    k = int.from_bytes(hashlib.sha512(sig[:32] + pub + msg).digest(), "little") % L
    rp = _add(_mul_base(s), _mul_var((L - k) % L, a_pt))
    return point_encode(rp) == sig[:32]


# ======================================================================================================
# Identity v2: public identity validity, node id, domain-separated signatures
# ======================================================================================================
_IDENTITY_VALID = {}


def identity_valid(pub64):
    """Both halves non-zero; the Ed25519 half decodes to a canonical on-curve point that is not of small
    order (and, see REQUIRE_PRIME_ORDER_SUBGROUP, lies in the prime-order subgroup)."""
    hit = _IDENTITY_VALID.get(pub64)
    if hit is not None:
        return hit
    ok = False
    if len(pub64) == 64 and pub64[:32] != ZERO32 and pub64[32:] != ZERO32:
        p = point_decode(pub64[32:])
        ok = p is not None and not is_small_order(p) and (not REQUIRE_PRIME_ORDER_SUBGROUP or in_prime_subgroup(p))
    _IDENTITY_VALID[pub64] = ok
    return ok


def node_id_of(pub64):
    return hashlib.sha256(b"pathweft/node-id/v2\0" + pub64).digest()


class Identity:
    """A test identity from a 32-byte seed, derived as in identity v2."""

    def __init__(self, seed):
        _, self.sign_seed, self.x_pub, self.s_pub, _ = idv2.identity(seed)
        self.public = self.x_pub + self.s_pub
        self.node_id = node_id_of(self.public)

    def sign(self, domain, message):
        return ed25519_sign(self.sign_seed, domain + b"\x00" + message)


def verify_domain(pub64, domain, message, sig):
    return ed25519_verify(pub64[32:], domain + b"\x00" + message, sig)


# ======================================================================================================
# Section 1: events, exact encoding, strict decoding
# ======================================================================================================
class Malformed(Exception):
    def __init__(self, reason):
        Exception.__init__(self, reason)
        self.reason = reason


class Event:
    """A structurally valid event. Fields not used by the type stay None."""
    __slots__ = ("wire", "M", "sig", "type", "group_id", "author", "parents", "id", "name", "channel",
                 "creator_identity", "nonce", "identity", "replaces", "label", "target", "new_node")


def event_id_of(M):
    return hashlib.sha256(DOMAIN_ID + b"\x00" + M).digest()


def valid_name(b):
    return (all(0x20 <= c <= 0x7E for c in b) and not b.startswith(b" ") and not b.endswith(b" ")
            and b"  " not in b)


def valid_label(b):
    return all(48 <= c <= 57 or 65 <= c <= 90 or 97 <= c <= 122 or c in (45, 95) for c in b)


def valid_channel(b):
    if not 1 <= len(b) <= 64:
        return False
    for seg in b.split(b"."):
        if not seg or not 97 <= seg[0] <= 122:
            return False
        if not all(97 <= c <= 122 or 48 <= c <= 57 or c == 95 for c in seg):
            return False
    return True


def decode(wire):
    """Strict decoding. Returns an Event or raises Malformed(reason); the check order is the order of the
    MALFORMED codes in the module docstring."""
    wire = bytes(wire)
    n = len(wire)
    if n < 131:
        raise Malformed("too_short")
    if n > MAX_EVENT_WIRE:
        raise Malformed("oversize")
    M, sig = wire[:-64], wire[-64:]
    if M[0] != 1:
        raise Malformed("bad_version")
    t = M[1]
    if t not in TYPE_NAME:
        raise Malformed("bad_type")
    npar = M[66]
    if npar > MAX_PARENTS:
        raise Malformed("too_many_parents")
    if t == CREATE and npar != 0:
        raise Malformed("create_with_parents")
    if t != CREATE and npar == 0:
        raise Malformed("no_parents")
    if len(M) < 67 + 32 * npar:
        raise Malformed("bad_length")
    parents = [M[67 + 32 * i: 99 + 32 * i] for i in range(npar)]
    if any(parents[i] >= parents[i + 1] for i in range(npar - 1)):
        raise Malformed("parents_unsorted")
    e = Event()
    e.wire, e.M, e.sig, e.type = wire, M, sig, t
    e.group_id, e.author, e.parents = M[2:34], M[34:66], tuple(parents)
    e.name = e.channel = e.creator_identity = e.nonce = e.identity = e.replaces = e.label = None
    e.target = e.new_node = None
    if t == CREATE and e.group_id != ZERO32:
        raise Malformed("create_group_id")
    body = M[67 + 32 * npar:]
    # ---- framing (lengths) ----
    if t == CREATE:
        pos = 0
        if len(body) < 1:
            raise Malformed("bad_length")
        nl = body[0]
        if not 1 <= nl <= 48:
            raise Malformed("bad_name_length")
        pos = 1
        if len(body) < pos + nl + 1:
            raise Malformed("bad_length")
        e.name = body[pos:pos + nl]
        pos += nl
        cl = body[pos]
        if not 1 <= cl <= 64:
            raise Malformed("bad_channel_length")
        pos += 1
        if len(body) < pos + cl + 64 + 16:
            raise Malformed("bad_length")
        e.channel = body[pos:pos + cl]
        pos += cl
        e.creator_identity = body[pos:pos + 64]
        e.nonce = body[pos + 64:pos + 80]
        if len(body) > pos + 80:
            raise Malformed("trailing_bytes")
    elif t == ADD:
        if len(body) < 64 + 32 + 1:
            raise Malformed("bad_length")
        ll = body[96]
        if ll > 32:
            raise Malformed("bad_label_length")
        if len(body) < 97 + ll:
            raise Malformed("bad_length")
        e.identity, e.replaces, e.label = body[:64], body[64:96], body[97:97 + ll]
        if len(body) > 97 + ll:
            raise Malformed("trailing_bytes")
    elif t in (REMOVE, PROMOTE, DEMOTE):
        if len(body) < 32:
            raise Malformed("bad_length")
        if len(body) > 32:
            raise Malformed("trailing_bytes")
        e.target = body
    else:  # LEAVE
        if body:
            raise Malformed("trailing_bytes")
    # ---- content ----
    if t == CREATE:
        if not valid_name(e.name):
            raise Malformed("bad_name")
        if not valid_channel(e.channel):
            raise Malformed("bad_channel")
        if not identity_valid(e.creator_identity):
            raise Malformed("bad_identity")
        if e.author != node_id_of(e.creator_identity):
            raise Malformed("create_author_mismatch")
    elif t == ADD:
        if not identity_valid(e.identity):
            raise Malformed("bad_identity")
        if not valid_label(e.label):
            raise Malformed("bad_label")
        e.new_node = node_id_of(e.identity)
    e.id = event_id_of(M)
    return e


# ---- encoding (used by the generator and the tests) ------------------------------------------------------
def encode_body(t, **f):
    if t == CREATE:
        return (bytes([len(f["name"])]) + f["name"] + bytes([len(f["channel"])]) + f["channel"]
                + f["creator_identity"] + f["nonce"])
    if t == ADD:
        return f["identity"] + f.get("replaces", ZERO32) + bytes([len(f.get("label", b""))]) + f.get("label", b"")
    if t in (REMOVE, PROMOTE, DEMOTE):
        return f["target"]
    return b""


def assemble_M(version, t, group_id, author, parents, body):
    return bytes([version, t]) + group_id + author + bytes([len(parents)]) + b"".join(parents) + body


def sign_M(identity, M):
    return M + identity.sign(DOMAIN_SIG, M)


def build_wire(signer, t, group_id, parents, **fields):
    """An honest, correctly signed event. Parents are sorted ascending here (honest authors)."""
    M = assemble_M(1, t, group_id, signer.node_id, sorted(parents), encode_body(t, **fields))
    return sign_M(signer, M)


# ======================================================================================================
# Canonical order and effects (section 4.3)
# ======================================================================================================
def canonical_order(events, partial=False):
    """Section 4.3 by its definition: repeatedly place, among the events whose parents are all placed,
    the one with the smallest (class, id). `events` maps id -> Event. With partial=True events whose
    ancestors are not all present are never placed (they stay waiting); otherwise the set must be closed."""
    remaining, children, heap = {}, {}, []
    for i, e in events.items():
        remaining[i] = len(e.parents)
        for p in e.parents:
            children.setdefault(p, []).append(i)
    for i, e in events.items():
        if remaining[i] == 0:
            heap.append((CLASS[e.type], i))
    heapq.heapify(heap)
    out = []
    while heap:
        _, i = heapq.heappop(heap)
        out.append(events[i])
        for c in children.get(i, ()):
            remaining[c] -= 1
            if remaining[c] == 0:
                heapq.heappush(heap, (CLASS[events[c].type], c))
    if not partial and len(out) != len(events):
        raise ValueError("set is not closed under parents")
    return out


class State:
    """Member map {node id: is_admin}, the number of admins and every id that was ever a member."""

    def __init__(self):
        self.members, self.admins, self.ever = {}, 0, set()

    def apply(self, e):
        """Section 4.3 effects. Returns 'applied', 'last_admin_kept', 'member_cap' or 'noop'.
        Literal reading of 4.3: an add that is not inserted, whether the member is already present or the
        group is full, is a no-op reported as `conflict: member_cap`. Other effects on an absent target
        (promote, remove, demote of a non-member, leave by a non-member) are silent no-ops; the spec names
        no report for them (spec question)."""
        m, t = self.members, e.type
        if t == CREATE:
            m.clear()
            m[e.author] = True
            self.admins = 1
            self.ever.add(e.author)
            return "applied"
        if t == ADD:
            if e.new_node in m or len(m) >= MAX_MEMBERS:
                return "member_cap"
            m[e.new_node] = False
            self.ever.add(e.new_node)
            return "applied"
        if t == PROMOTE:
            if e.target in m and not m[e.target]:
                m[e.target] = True
                self.admins += 1
                return "applied"
            return "noop"
        if t == REMOVE or t == DEMOTE or t == LEAVE:
            who = e.author if t == LEAVE else e.target
            if who not in m or (t == DEMOTE and not m[who]):
                return "noop"
            if m[who] and self.admins == 1:
                return "last_admin_kept"
            if t == DEMOTE:
                m[who] = False
                self.admins -= 1
            else:
                if m[who]:
                    self.admins -= 1
                del m[who]
            return "applied"
        return "noop"


def replay(events_in_order):
    st, log = State(), []
    for e in events_in_order:
        log.append((e, st.apply(e)))
    return st, log


# ======================================================================================================
# Section 3: local validity of one event
# ======================================================================================================
def local_check(e, group_id, parents_ok, anc_events):
    """None if e is locally ok, else the first INVALID reason. `anc_events` is a callable returning the
    ancestors of e as Events in canonical order; it is only called when parents_ok."""
    if e.type == CREATE:
        if e.id != group_id:
            return "wrong_group"
    elif e.group_id != group_id:
        return "wrong_group"
    if not parents_ok:
        return "parent_not_ok"
    anc = anc_events() if e.type != CREATE else []
    if e.type == CREATE:
        pub = e.creator_identity
    else:
        pub = None
        for a in anc:
            if a.type == CREATE and a.author == e.author:
                pub = a.creator_identity
                break
            if a.type == ADD and a.new_node == e.author:
                pub = a.identity
                break
        if pub is None:
            return "author_unknown"
    if not verify_domain(pub, DOMAIN_SIG, e.M, e.sig):
        return "bad_signature"
    if e.type == CREATE:
        return None
    n = len(anc)
    if n + 1 > MAX_EVENTS:
        return "log_full"
    if sum(1 for a in anc if a.author == e.author) >= MAX_PER_AUTHOR:
        return "author_cap"
    if n >= RESERVE_FROM and e.type not in (REMOVE, DEMOTE, LEAVE):
        return "log_reserve"
    st, _ = replay(anc)
    m, t = st.members, e.type
    if e.author not in m:
        return "author_not_member"      # D-20: before author_not_admin, for every type
    is_admin = m.get(e.author) is True
    if t == ADD:
        if not is_admin:
            return "author_not_admin"
        if e.new_node in m:
            return "add_already_member"
        if len(m) >= MAX_MEMBERS:
            return "members_full"
        if e.replaces != ZERO32 and not (e.replaces in st.ever and e.replaces not in m):
            return "replaces_invalid"
    elif t == REMOVE:
        if not is_admin:
            return "author_not_admin"
        if e.target not in m:
            return "target_not_member"
        if e.target == e.author:
            return "remove_self"
        if m[e.target] and st.admins < 2:
            return "last_admin"
    elif t == PROMOTE:
        if not is_admin:
            return "author_not_admin"
        if e.target not in m:
            return "target_not_member"
        if m[e.target]:
            return "target_already_admin"
    elif t == DEMOTE:
        if not is_admin:
            return "author_not_admin"
        if not m.get(e.target):
            return "target_not_admin"
        if st.admins < 2:
            return "last_admin"
    elif t == LEAVE:
        if is_admin and st.admins < 2:
            return "last_admin"
    return None


def claim(copies, group_id, parents_ok, anc_events):
    """Section 10 (D-19, S-30): copies of one event id (same M, possibly different signatures) in arrival
    order. The first copy whose signature checked claims the id. Returns (copy, reason) where reason is
    local_check's verdict for the claiming copy, or (None, "bad_signature") when every copy fails its
    signature: those copies are dropped and the id is not held. A failure before the signature step
    (wrong_group, parent_not_ok, author_unknown) does not depend on the signature, so the first copy stands."""
    for c in copies:
        r = local_check(c, group_id, parents_ok, anc_events)
        if r != "bad_signature":
            return c, r
    return None, "bad_signature"


# ======================================================================================================
# Section 4: RESOLVE
# ======================================================================================================
def bits(x):
    while x:
        low = x & -x
        yield low.bit_length() - 1
        x ^= low


class Dag:
    """Every checked event (locally ok or not) with a dense index and its ancestor set as a bitset over
    indexes. Parents always have lower indexes."""

    def __init__(self):
        self.events, self.by_idx, self.idx, self.anc = {}, [], {}, {}

    def add(self, e):
        a = 0
        for p in e.parents:
            a |= self.anc[p] | (1 << self.idx[p])
        self.idx[e.id] = len(self.by_idx)
        self.by_idx.append(e.id)
        self.events[e.id] = e
        self.anc[e.id] = a

    def anc_events(self, i):
        return [self.events[self.by_idx[k]] for k in bits(self.anc[i])]

    def concurrent(self, a, b):
        return a != b and not (self.anc[a] >> self.idx[b]) & 1 and not (self.anc[b] >> self.idx[a]) & 1


NO_RANK = (1 << 60, b"\xff" * 32)


def rank(dag, e, m):
    """Section 4.1: the minimum over the events g in anc(e) that make m an admin (the create by m, or a
    promote of m) of (|anc(g)|, id(g)); lower is more senior."""
    best = NO_RANK
    for k in bits(dag.anc[e]):
        g = dag.events[dag.by_idx[k]]
        if (g.type == CREATE and g.author == m) or (g.type == PROMOTE and g.target == m):
            c = (dag.anc[g.id].bit_count(), g.id)
            if c < best:
                best = c
    return best


class Evaluation:
    pass


MUTATION = None    # self-test only (section 11 item 6): "literal" | "no_round2" | "no_exception"


def ground(ok, events, attackers):
    """Grounded evaluation (section 4.2 step 3) of an attack relation `attackers` (event -> list of attackers)
    over the locally ok events `ok`. Returns (ACC, REJ); events in neither set are undecided."""
    acc, rej = set(), set()
    changed = True
    while changed:
        changed = False
        for i in ok:
            if i in acc or i in rej:
                continue
            ps = events[i].parents
            if any(p in rej for p in ps) or any(a in acc for a in attackers[i]):
                rej.add(i)
                changed = True
            elif all(p in acc for p in ps) and all(a in rej for a in attackers[i]):
                acc.add(i)
                changed = True
    return acc, rej


def evaluate(dag, ok_ids):
    """Steps 2 to 4 of RESOLVE (section 4.2, as changed by D-19) over the locally ok events `ok_ids` (a list;
    order does not matter)."""
    ev = Evaluation()
    ok = list(ok_ids)
    ok.sort(key=lambda i: dag.idx[i])
    events = dag.events
    by_author = {}
    for i in ok:
        by_author.setdefault(events[i].author, []).append(i)
    in_past = lambda x, e: (dag.anc[e] >> dag.idx[x]) & 1      # x is an ancestor of e
    # ---- step 2: the literal attacks (4.1) and the mutual pairs ----
    rank_cache = {}

    def rk(e):
        r = rank_cache.get(e)
        if r is None:
            r = rank_cache[e] = rank(dag, e, events[e].author)
        return r

    literal = {i: [] for i in ok}
    mutual = {}          # frozenset({q, x}) -> senior event id, or None when the ranks are equal
    for q in ok:
        eq = events[q]
        if eq.type not in (REMOVE, DEMOTE):
            continue
        for x in by_author.get(eq.target, ()):
            ex = events[x]
            if x == q or not dag.concurrent(q, x):
                continue
            if not (eq.type == REMOVE or ex.type in (ADD, REMOVE, PROMOTE, DEMOTE)):
                continue
            if ex.type in (REMOVE, DEMOTE) and ex.target == eq.author:     # a mutual pair
                rq, rx = rk(q), rk(x)
                mutual[frozenset((q, x))] = q if rq < rx else (x if rx < rq else None)
                if rq < rx:
                    literal[x].append(q)       # the junior event never attacks its senior event
            else:
                literal[x].append(q)
    pairs = sorted((next(iter(pair - {w})), w) for pair, w in mutual.items() if w is not None)    # (junior j, senior s)
    # ---- step 3: round 1 relation: a junior event does not attack events in the past of its senior event ----
    drop_pairs = [] if MUTATION == "literal" else pairs
    round1 = {x: [q for q in literal[x] if not any(j == q and in_past(x, s) for j, s in drop_pairs)] for x in ok}
    acc, rej = ground(ok, events, round1)
    attackers = round1
    if pairs and MUTATION not in ("literal", "no_round2"):
        # ---- step 3b: round 2 relation, from ACC1 ----
        acc1 = acc
        protected = {}   # author -> bitset: events that an accepted (non step-down) remove or demote of that author had seen
        for r in acc1:
            er = events[r]
            if er.type in (REMOVE, DEMOTE) and er.author != er.target:
                protected[er.target] = protected.get(er.target, 0) | dag.anc[r]
        attackers = {x: list(round1[x]) for x in ok}
        for j, s in pairs:
            if s in acc1:
                continue             # the senior event survived round 1: keep the round 1 relation for this pair
            for x in ok:
                if j in literal[x] and j not in attackers[x] and in_past(x, s):
                    if MUTATION != "no_exception" and (protected.get(events[x].author, 0) >> dag.idx[x]) & 1:
                        continue     # an accepted removal of x's author had x in its past: x stands
                    attackers[x].append(j)
        acc, rej = ground(ok, events, attackers)
    undecided = [i for i in ok if i not in acc and i not in rej]     # whatever is still undecided is rejected
    reasons = {}
    for i in ok:
        if i in acc:
            continue
        if any(p in rej for p in events[i].parents):
            reasons[i] = "parent_rejected"      # D-20: a rejected parent first, even if an accepted event attacks it
        elif any(a in acc for a in attackers[i]):
            reasons[i] = "attacked"
        else:
            reasons[i] = "undecided"
    ev.ok, ev.acc, ev.reasons, ev.undecided = ok, acc, reasons, undecided
    ev.attackers, ev.mutual, ev.by_author = attackers, mutual, by_author
    ev.literal, ev.pairs = literal, pairs
    # ---- step 4: members: replay ACC in canonical order (4.3), by definition ----
    order = canonical_order({i: events[i] for i in acc})
    ev.canonical = [e.id for e in order]
    ev.state, ev.log = replay(order)
    return ev


class Resolution:
    pass


def assemble(group_id, held, dag, local_reason, waiting, dropped=frozenset()):
    """Build the full result. `held` maps id -> Event for every decodable event, `dag` contains the checked
    ones, `local_reason` maps each checked id to None (ok) or an INVALID code, `waiting` is the set of held
    ids that could not be checked yet, `dropped` the ids all of whose copies failed their signature (not held)."""
    ok_ids = [i for i, r in local_reason.items() if r is None]
    ev = evaluate(dag, ok_ids)
    res = Resolution()
    res.group_id, res.held, res.dag, res.ev, res.dropped = group_id, held, dag, ev, frozenset(dropped)
    verdict = {i: ("invalid", "bad_signature") for i in dropped}
    for i in held:
        if i in waiting:
            verdict[i] = ("buffered", "missing_ancestor")
        elif local_reason[i] is not None:
            verdict[i] = ("invalid", local_reason[i])
        elif i in ev.acc:
            verdict[i] = ("accepted", None)
        else:
            verdict[i] = ("rejected", ev.reasons[i])
    res.verdict = verdict
    res.acc = ev.acc
    res.members = dict(ev.state.members)
    res.reports = make_reports(res)
    return res


def resolve(held, group_id, copies=None):
    """Batch RESOLVE over decodable events (`held`: id -> Event). Events with a missing ancestor are
    buffered; the rest are checked in canonical order (the canonical order of any parent-closed subset is the
    restriction of the global one, so each event's past is replayed from that order). `copies` maps an id to
    all its copies in arrival order (default: the one in `held`); see claim()."""
    held = dict(held)
    copies = copies or {i: [e] for i, e in held.items()}
    dropped = set()
    while True:
        placed = canonical_order(held, partial=True)
        dag, local_reason, gone = Dag(), {}, None
        for e in placed:
            dag.add(e)
            i = e.id
            parents_ok = all(local_reason[p] is None for p in e.parents)
            c, r = claim(copies[i], group_id, parents_ok, lambda i=i: dag.anc_events(i))
            if c is None:
                gone = i
                break
            held[i] = dag.events[i] = c
            local_reason[i] = r
        if gone is None:
            break
        del held[gone]            # every copy failed its signature: dropped, the id is not held, its children wait
        dropped.add(gone)
    waiting = set(held) - set(local_reason)
    res = assemble(group_id, held, dag, local_reason, waiting, dropped)
    res.copies = copies
    return res


def make_reports(res):
    ev, dag, held, verdict = res.ev, res.dag, res.held, res.verdict
    hx = lambda b: b.hex()
    rep = {"member_added": [], "member_removed": [], "role_changed": [], "conflict": [],
           "rejected_event": [], "log_full": [], "log_gap": []}
    conflicts = []
    for e, eff in ev.log:
        if eff == "applied":
            if e.type == CREATE:
                rep["member_added"].append({"event": hx(e.id), "introduced_by": hx(e.author), "member": hx(e.author)})
            elif e.type == ADD:
                rep["member_added"].append({"event": hx(e.id), "introduced_by": hx(e.author), "member": hx(e.new_node)})
            elif e.type == REMOVE:
                rep["member_removed"].append({"event": hx(e.id), "by": hx(e.author), "member": hx(e.target), "reason": "removed"})
            elif e.type == LEAVE:
                rep["member_removed"].append({"event": hx(e.id), "by": hx(e.author), "member": hx(e.author), "reason": "left"})
            elif e.type == PROMOTE:
                rep["role_changed"].append({"event": hx(e.id), "by": hx(e.author), "member": hx(e.target), "from": "member", "to": "admin"})
            elif e.type == DEMOTE:
                rep["role_changed"].append({"event": hx(e.id), "by": hx(e.author), "member": hx(e.target), "from": "admin", "to": "member"})
        elif eff in ("last_admin_kept", "member_cap"):
            conflicts.append({"events": [hx(e.id)], "kind": eff})
    # author_fork (D-20): one entry per author: the locally ok events of that author that are concurrent with
    # another locally ok event of theirs
    for a, ids in ev.by_author.items():
        forked = {i for x, i in enumerate(ids) for j in ids[x + 1:] if dag.concurrent(i, j)} | \
                 {j for x, i in enumerate(ids) for j in ids[x + 1:] if dag.concurrent(i, j)}
        if forked:
            conflicts.append({"events": sorted(hx(i) for i in forked), "kind": "author_fork", "member": hx(a)})
    # mutual_removal (D-20): one entry per unordered pair of people: every event in a mutual pair between them
    # and, of those, the events that were the senior event of at least one pair
    people = {}
    for pair, senior in ev.mutual.items():
        i, j = tuple(pair)
        key = tuple(sorted((held[i].author, held[j].author)))
        ent = people.setdefault(key, (set(), set()))
        ent[0].update(pair)
        if senior is not None:
            ent[1].add(senior)
    for key, (evs, seniors) in people.items():
        conflicts.append({"events": sorted(hx(i) for i in evs), "kind": "mutual_removal",
                          "members": [hx(m) for m in key], "senior": sorted(hx(i) for i in seniors)})
    if ev.undecided:
        conflicts.append({"events": sorted(hx(i) for i in ev.undecided), "kind": "cycle"})
    conflicts.sort(key=lambda c: (c["kind"], c["events"]))
    rep["conflict"] = conflicts
    for i in sorted(set(held) | res.dropped):
        v, r = verdict[i]
        if v in ("invalid", "rejected"):
            rep["rejected_event"].append({"event": hx(i), "reason": r})
            if r in ("log_full", "author_cap", "log_reserve"):
                rep["log_full"].append({"event": hx(i), "reason": r})
    missing = sorted({p for e in held.values() for p in e.parents if p not in held})
    if missing:
        rep["log_gap"].append({"missing": [hx(p) for p in missing]})
    return rep


# ======================================================================================================
# An incremental node: receive events one at a time, buffer those with unchecked parents
# ======================================================================================================
class Node:
    """Property (vi): incremental processing equals the batch function. Each event is checked once, when all
    its parents have been checked; its past is replayed with canonical_order() applied to the ancestor set
    itself (the definition), not to the global order. The buffer is unbounded (section 7 limits are out of scope).
    Copies of one id: a copy whose id is already held and checked is a duplicate; copies of an id that is still
    waiting are all kept (nothing was checked yet); the first whose signature checks claims the id (section 10)."""

    def __init__(self, group_id):
        self.group_id, self.held, self.waiting = group_id, {}, {}
        self.dag, self.local_reason = Dag(), {}
        self.copies, self.dropped = {}, set()

    def receive(self, wire):
        try:
            e = decode(wire)
        except Malformed:
            return "malformed"
        if e.id in self.local_reason or any(c.wire == wire for c in self.copies.get(e.id, ())):
            return "duplicate"       # the id is held by a checked copy, or these exact bytes are already waiting
        self.dropped.discard(e.id)   # an id whose copies all failed is not held: a new copy starts afresh
        self.copies.setdefault(e.id, []).append(e)
        if e.id not in self.held:
            self.held[e.id] = e
            self.waiting[e.id] = e
        self._release()
        return "held"

    def _release(self):
        progress = True
        while progress:
            progress = False
            for i in sorted(self.waiting):
                e = self.waiting[i]
                if all(p in self.local_reason for p in e.parents):
                    self.dag.add(e)
                    parents_ok = all(self.local_reason[p] is None for p in e.parents)
                    c, r = claim(self.copies[i], self.group_id, parents_ok,
                                 lambda i=i: canonical_order({a.id: a for a in self.dag.anc_events(i)}))
                    del self.waiting[i]
                    if c is None:    # every copy so far failed its signature: dropped, the id is not held
                        del self.held[i]
                        self.copies[i] = []
                        self.dropped.add(i)
                        self._unadd(i)
                    else:
                        self.held[i] = self.dag.events[i] = c
                        self.local_reason[i] = r
                    progress = True

    def _unadd(self, i):
        """Take the dropped event back out of the dag (it is the last one added, indexes stay dense)."""
        d = self.dag
        assert d.by_idx[-1] == i
        d.by_idx.pop()
        del d.events[i], d.idx[i], d.anc[i]

    def resolution(self):
        res = assemble(self.group_id, dict(self.held), self.dag, dict(self.local_reason), set(self.waiting), self.dropped)
        res.copies = self.copies
        return res


# ======================================================================================================
# Transcript runner
# ======================================================================================================
def acc_digest(acc):
    return hashlib.sha256(b"".join(sorted(acc))).hexdigest()


def members_digest(members):
    return hashlib.sha256(b"".join(n + bytes([1 if a else 0]) for n, a in sorted(members.items()))).hexdigest()


def entry_verdicts(entries, wires, res):
    """Verdict per input entry (section 10, D-19). Entries with the same id: an entry whose exact bytes appeared
    in an earlier entry is a duplicate. Otherwise, if the id is held (a copy's signature checked): the claiming
    copy gets the verdict of the event, an earlier copy was dropped for its signature (invalid, bad_signature),
    a later copy is a duplicate of the held event. If every copy failed its signature each is invalid,
    bad_signature. If no copy could be checked yet (missing ancestor) each is buffered."""
    by_id = {}
    for en in entries:
        if en["id"] is not None:
            by_id.setdefault(en["id"], []).append(en)
    for hid, ens in by_id.items():
        i = bytes.fromhex(hid)
        claimed = res.held[i].wire if i in res.held and i in res.dag.events else None   # the claiming copy's bytes
        claimed_pos = next((en["index"] for en in ens if claimed is not None and wires[en["index"]] == claimed), None)
        first_seen = set()
        for en in ens:
            w = wires[en["index"]]
            if w in first_seen:
                en["verdict"], en["reason"] = "duplicate", "same_id"
            elif i in res.dropped:
                en["verdict"], en["reason"] = "invalid", "bad_signature"
            elif claimed is None:
                en["verdict"], en["reason"] = res.verdict[i]          # buffered: nothing was checked
            elif w == claimed:
                en["verdict"], en["reason"] = res.verdict[i]
            elif en["index"] < claimed_pos:
                en["verdict"], en["reason"] = "invalid", "bad_signature"
            else:
                en["verdict"], en["reason"] = "duplicate", "same_id"
            first_seen.add(w)


def run_scenario(sc):
    gid = bytes.fromhex(sc["group_id"])
    wires = [bytes.fromhex(h) for h in sc["events"]]
    held, copies, entries = {}, {}, []
    for i, w in enumerate(wires):
        try:
            e = decode(w)
        except Malformed as m:
            entries.append({"index": i, "id": None, "verdict": "malformed", "reason": m.reason})
            continue
        entries.append({"index": i, "id": e.id.hex(), "verdict": None, "reason": None})
        cs = copies.setdefault(e.id, [])
        if all(c.wire != w for c in cs):
            cs.append(e)
        held.setdefault(e.id, e)
    res = resolve(held, gid, copies)
    entry_verdicts(entries, wires, res)
    members = sorted(res.members)
    out = {
        "name": sc["name"], "group_id": sc["group_id"], "events": entries,
        "canonical_order": [i.hex() for i in res.ev.canonical],
        "members": [m.hex() for m in members],
        "admins": [m.hex() for m in members if res.members[m]],
        "reports": res.reports,
        "arrivals": [],
    }
    for arrival in sc.get("arrivals", []):
        node = Node(gid)
        for k in arrival:
            node.receive(wires[k])
        r = node.resolution()
        out["arrivals"].append({"acc_digest": acc_digest(r.acc), "members_digest": members_digest(r.members),
                                "n_accepted": len(r.acc)})
    return out


def dumps(obj):
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=True) + "\n"


def run_file(in_path, out_path):
    with open(in_path) as f:
        data = json.load(f)
    assert data["format"] == IN_FORMAT, "unexpected input format"
    out = {"format": OUT_FORMAT, "scenarios": [run_scenario(sc) for sc in data["scenarios"]]}
    with open(out_path, "w") as f:
        f.write(dumps(out))
    return out


# ======================================================================================================
# Self-test
# ======================================================================================================
def _selftest_rfc8032():
    idv2.self_check()
    vectors = [
        ("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60", "",
         "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
         "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"),
        ("4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb", "72",
         "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
         "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"),
        ("c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7", "af82",
         "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
         "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a"),
    ]
    for seed, msg, pub, sig in vectors:
        seed, msg = bytes.fromhex(seed), bytes.fromhex(msg)
        assert ed25519_public(seed).hex() == pub == idv2.ed25519_public(seed).hex()
        assert ed25519_sign(seed, msg).hex() == sig, "RFC 8032 signature mismatch"
        assert ed25519_verify(bytes.fromhex(pub), msg, bytes.fromhex(sig))
        bad = bytearray(bytes.fromhex(sig))
        bad[10] ^= 1
        assert not ed25519_verify(bytes.fromhex(pub), msg, bytes(bad))
        assert not ed25519_verify(bytes.fromhex(pub), msg + b"x", bytes.fromhex(sig))
    # domain separation: a signature for domain A fails under domain B
    ident = Identity(hashlib.sha256(b"selftest identity").digest())
    s = ident.sign(b"domain-a", b"message")
    assert verify_domain(ident.public, b"domain-a", b"message", s)
    assert not verify_domain(ident.public, b"domain-b", b"message", s)
    # small-order and non-canonical points are rejected as identities
    assert identity_valid(ident.public)
    assert not identity_valid(ident.x_pub + (1).to_bytes(32, "little"))                 # identity point
    assert not identity_valid(ident.x_pub + (Q - 1).to_bytes(32, "little"))             # order 2
    assert not identity_valid(ZERO32 + ident.s_pub) and not identity_valid(ident.x_pub + ZERO32)
    assert not identity_valid(ident.x_pub + (Q + 1).to_bytes(32, "little"))             # y >= p
    print("ok   RFC 8032 signing and verification vectors, domain separation, identity validity")


def _names_to_ids(sc, out):
    by_name = {}
    for name, en in zip(sc["names"], out["events"]):
        by_name[name] = en
    return by_name


def _selftest_examples(data, outputs):
    labels = {i["label"]: i["node_id"] for i in data["identities"]}
    n = 0
    for sc, out in zip(data["scenarios"], outputs):
        if sc["kind"] not in ("example", "finding"):
            continue
        exp = sc["expect"]
        by_name = _names_to_ids(sc, out)
        for name in exp.get("accepted", []):
            assert by_name[name]["verdict"] == "accepted", (sc["name"], name, by_name[name])
        for name, reason in exp.get("rejected", {}).items():
            en = by_name[name]
            assert en["verdict"] == "rejected" and en["reason"] == reason, (sc["name"], name, en)
        if "members" in exp:
            assert sorted(labels[x] for x in exp["members"]) == out["members"], (sc["name"], "members")
        if "admins" in exp:
            assert sorted(labels[x] for x in exp["admins"]) == out["admins"], (sc["name"], "admins")
        kinds = {c["kind"] for c in out["reports"]["conflict"]}
        for k in exp.get("conflicts", []):
            assert k in kinds, (sc["name"], "missing conflict", k, kinds)
        if "admins_count" in exp:
            assert len(out["admins"]) == exp["admins_count"], (sc["name"], "admin count")
        if "introduced_by" in exp:    # {"member label": "introducer label"}
            for m, by in exp["introduced_by"].items():
                assert any(r["member"] == labels[m] and r["introduced_by"] == labels[by]
                           for r in out["reports"]["member_added"]), (sc["name"], "introduced_by", m)
        if exp.get("arrivals_equal_batch"):
            digest = acc_digest({bytes.fromhex(en["id"]) for en in out["events"] if en["verdict"] == "accepted"})
            assert out["arrivals"] and all(a["acc_digest"] == digest for a in out["arrivals"]), (sc["name"], "arrivals")
        n += 1
    assert n == 17, n    # examples 1 to 11, 6b and five S-29 regression cases (kind "finding")
    print("ok   worked examples 1 to 11 (and 6b) match section 5; five S-29 regression cases (%d scenarios in all)" % n)


def _held_from(sc):
    held = {}
    for h in sc["events"]:
        try:
            e = decode(bytes.fromhex(h))
        except Malformed:
            continue
        held[e.id] = e
    return held


def _undecided_outside_cycles(res):
    """Undecided events that do not lie on a cycle of the final attack relation and do not depend (by a parent
    or an attacker) on one that does: a ring of removals (example 8) is a genuine cycle."""
    ev = res.ev
    U = set(ev.undecided)
    out_edges = {}
    for x, qs in ev.attackers.items():
        for q in qs:
            out_edges.setdefault(q, []).append(x)

    def on_cycle(u):
        seen, stack = set(), list(out_edges.get(u, ()))
        while stack:
            y = stack.pop()
            if y == u:
                return True
            if y not in seen:
                seen.add(y)
                stack.extend(out_edges.get(y, ()))
        return False

    explained = {u for u in U if on_cycle(u)}
    changed = True
    while changed:
        changed = False
        for u in U - explained:
            if any(p in explained for p in res.held[u].parents) or any(a in explained for a in ev.attackers[u]):
                explained.add(u)
                changed = True
    return sorted(U - explained)


def _selftest_properties(data):
    tally = {"scenarios": 0, "events": 0, "accepted": 0, "attacked": 0, "parent_rejected": 0, "undecided": 0,
             "invalid": 0, "mutual_pairs": 0, "forks": 0, "last_admin_kept": 0, "member_cap": 0,
             "removed_member_concurrent_event_rejected": 0, "strong_removal_checks": 0,
             "senior_event_not_accepted": 0, "mutual_pairs_with_senior": 0, "senior_lost_in_cycle": 0,
             "undecided_outside_cycles": 0}
    prefix_checked = 0
    for sc in data["scenarios"]:
        if sc["kind"] != "random":
            continue
        gid = bytes.fromhex(sc["group_id"])
        held = _held_from(sc)
        res = resolve(held, gid)
        ev, dag = res.ev, res.dag
        tally["scenarios"] += 1
        tally["events"] += len(held)
        # (i) the result depends only on the set: permutations of the input and arrival orders with buffering
        base = (frozenset(res.acc), dict(res.members))
        rng = hashlib.sha256(sc["name"].encode()).digest()
        for k in range(3):
            perm = list(held.items())
            seed = int.from_bytes(hashlib.sha256(rng + bytes([k])).digest(), "big")
            perm.sort(key=lambda kv: hashlib.sha256(kv[0] + seed.to_bytes(32, "big")).digest())
            r2 = resolve(dict(perm), gid)
            assert (frozenset(r2.acc), dict(r2.members)) == base, (sc["name"], "permutation", k)
            assert r2.verdict == res.verdict and r2.reports == res.reports
        wires = [bytes.fromhex(h) for h in sc["events"]]
        for arrival in sc.get("arrivals", []):
            node = Node(gid)
            for i in arrival:
                node.receive(wires[i])
            rn = node.resolution()
            assert (frozenset(rn.acc), dict(rn.members)) == base, (sc["name"], "arrival order")
            assert rn.verdict == res.verdict and rn.reports == res.reports and rn.ev.canonical == ev.canonical
        # (vi) incremental processing equals the batch function after every prefix (first scenarios only)
        if prefix_checked < 8 and sc.get("arrivals"):
            prefix_checked += 1
            node, seen = Node(gid), {}
            for i in sc["arrivals"][0]:
                node.receive(wires[i])
                try:
                    e = decode(wires[i])
                    seen[e.id] = e
                except Malformed:
                    continue
                rb, rn = resolve(dict(seen), gid), node.resolution()
                assert rb.verdict == rn.verdict and rb.members == rn.members, (sc["name"], "prefix", i)
        # (v) every accepted event's parents are accepted
        for i in res.acc:
            assert all(p in res.acc for p in held[i].parents), (sc["name"], "parent of accepted not accepted")
        # every resolved state has at least one admin, also the past state S(e) of every locally ok event
        assert any(res.members.values()), (sc["name"], "no admin")
        for i in ev.ok:
            if held[i].type == CREATE:
                continue              # the create has an empty past
            past, _ = replay(dag.anc_events(i))
            assert past.admins >= 1, (sc["name"], "no admin in a past state")
        # (ii) strong removal and (iii) a removed member's concurrent add is rejected
        for q in res.acc:
            eq = held[q]
            if eq.type not in (REMOVE, DEMOTE):
                continue
            for x in ev.by_author.get(eq.target, ()):
                ex = held[x]
                if x == q or not dag.concurrent(q, x):
                    continue
                if eq.type == DEMOTE and ex.type not in (ADD, REMOVE, PROMOTE, DEMOTE):
                    continue
                if frozenset((q, x)) in ev.mutual:
                    continue      # mutual pairs are covered by (iv)
                assert x not in res.acc, (sc["name"], "strong removal violated")
                tally["strong_removal_checks"] += 1
                if ex.type == ADD:
                    assert res.verdict[x][0] == "rejected"
                    tally["removed_member_concurrent_event_rejected"] += 1
        # (iv) strong form: for every mutual pair with a senior event, the senior event is accepted unless it is
        # rejected for another reason; never both sides accepted. "Another reason" is decided by an oracle that
        # drops every junior attack (the plain statement of the rule): a senior event that the oracle does not
        # accept is out for another reason. A senior event the oracle accepts but RESOLVE does not is a violation,
        # except when it is undecided on a cycle of attacks that runs through the attack relation (tallied).
        oracle_att = {x: [q for q in ev.literal[x] if q not in {j for j, _ in ev.pairs}] for x in ev.ok}
        oracle_acc, _ = ground(ev.ok, held, oracle_att)
        outside = _undecided_outside_cycles(res)
        for pair, winner in ev.mutual.items():
            a, b = tuple(pair)
            assert not (winner is not None and a in res.acc and b in res.acc), (sc["name"], "both sides of a mutual pair accepted")
            if winner is None:
                continue
            tally["mutual_pairs_with_senior"] += 1
            loser = b if winner == a else a
            if winner not in res.acc:
                tally["senior_event_not_accepted"] += 1
                if winner in oracle_acc:
                    assert res.verdict[winner][1] == "undecided" and winner not in outside, (sc["name"], "senior event lost without another reason")
                    tally["senior_lost_in_cycle"] += 1
            else:
                assert loser not in res.acc, (sc["name"], "junior side survived")
        tally["undecided_outside_cycles"] += len(outside)
        # report shape (D-20): one author_fork entry per author, one mutual_removal entry per pair of people
        conf = res.reports["conflict"]
        assert conf == sorted(conf, key=lambda c: (c["kind"], c["events"])), (sc["name"], "conflict order")
        forks = [c for c in conf if c["kind"] == "author_fork"]
        assert len({c["member"] for c in forks}) == len(forks), (sc["name"], "two author_fork entries for one author")
        for c in forks:
            assert c["events"] == sorted(c["events"]) and len(c["events"]) >= 2 and set(c) == {"events", "kind", "member"}
        duels = [c for c in conf if c["kind"] == "mutual_removal"]
        assert len({tuple(c["members"]) for c in duels}) == len(duels), (sc["name"], "two mutual_removal entries for one pair")
        for c in duels:
            assert set(c) == {"events", "kind", "members", "senior"} and c["members"] == sorted(c["members"])
            assert c["events"] == sorted(c["events"]) and set(c["senior"]) <= set(c["events"]) and c["senior"] == sorted(c["senior"])
        # coverage
        for v, r in res.verdict.values():
            if v == "accepted":
                tally["accepted"] += 1
            elif v == "invalid":
                tally["invalid"] += 1
            elif v == "rejected":
                tally[r] += 1
        tally["mutual_pairs"] += len(ev.mutual)
        for c in res.reports["conflict"]:
            if c["kind"] == "author_fork":
                tally["forks"] += 1
            elif c["kind"] in ("last_admin_kept", "member_cap"):
                tally[c["kind"]] += 1
    assert tally["scenarios"] >= 50, tally
    for k in ("attacked", "parent_rejected", "mutual_pairs", "mutual_pairs_with_senior", "forks", "strong_removal_checks",
              "removed_member_concurrent_event_rejected", "invalid"):
        assert tally[k] > 0, ("vacuous property run", k, tally)
    print("ok   properties (i), (ii), (iii), (iv) strong form, (v) and incremental = batch over %d random DAGs"
          % tally["scenarios"])
    print("     (iv): in %d mutual pairs with a senior event the senior event was accepted unless the oracle (all junior"
          " attacks dropped) rejects it too; %d senior events stayed undecided on a genuine cycle."
          % (tally["mutual_pairs_with_senior"], tally["senior_lost_in_cycle"]))
    print("     coverage:", ", ".join("%s=%d" % kv for kv in sorted(tally.items())))


def _selftest_mutation_rank(data):
    """Mutation check from section 11 item 6: rank from every grant in the log instead of the event's own
    past must flip example 11."""
    sc = next(s for s in data["scenarios"] if s["name"] == "example-11")
    held = _held_from(sc)
    global rank
    real = rank

    def bad_rank(dag, e, m):
        best = NO_RANK
        for i, g in dag.events.items():
            if (g.type == CREATE and g.author == m) or (g.type == PROMOTE and g.target == m):
                c = (dag.anc[i].bit_count(), i)
                best = min(best, c)
        return best

    rank = bad_rank
    try:
        res = resolve(held, bytes.fromhex(sc["group_id"]))
    finally:
        rank = real
    by_name = dict(zip(sc["names"], sc["events"]))
    cid = decode(bytes.fromhex(by_name["remove(C) by B"])).id
    assert res.verdict[cid][0] != "accepted", "mutation not detected"
    print("ok   mutation check: ranking from all grants flips example 11")


def _selftest_mutation_rounds(data):
    """Section 11 item 6 for D-19: each part of the two-round rule has a named regression scenario that fails
    without it."""
    global MUTATION
    by = {sc["name"]: sc for sc in data["scenarios"]}

    def passes(name):
        sc = by[name]
        out = run_scenario(sc)
        ids = _names_to_ids(sc, out)
        exp = sc["expect"]
        return all(ids[n]["verdict"] == "accepted" for n in exp["accepted"]) and \
            all(ids[n]["verdict"] == "rejected" and ids[n]["reason"] == r for n, r in exp["rejected"].items())

    for mutation, scenario in (("literal", "finding-stale-honest"), ("literal", "finding-6-stale"),
                               ("no_round2", "finding-s29-senior-out"), ("no_exception", "finding-s29-seen-by-remover")):
        assert passes(scenario), scenario
        MUTATION = mutation
        try:
            assert not passes(scenario), ("mutation not detected", mutation, scenario)
        finally:
            MUTATION = None
    print("ok   mutation checks: the literal rule (no junior drop), no second round and no 'seen by a removal' exception each fail a named scenario")


def self_test(input_path=None):
    t0 = __import__("time").time()
    _selftest_rfc8032()
    path = input_path or os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "docs",
                                      "groups-membership-transcript-input.json")
    with open(path) as f:
        data = json.load(f)
    assert data["format"] == IN_FORMAT
    outputs = [run_scenario(sc) for sc in data["scenarios"]
               if sc["kind"] in ("example", "finding", "malformed", "local_rules")]
    names = [sc["name"] for sc in data["scenarios"] if sc["kind"] in ("example", "finding", "malformed", "local_rules")]
    by_name = dict(zip(names, outputs))
    _selftest_examples({"identities": data["identities"],
                        "scenarios": [sc for sc in data["scenarios"] if sc["kind"] in ("example", "finding")]},
                       [by_name[sc["name"]] for sc in data["scenarios"] if sc["kind"] in ("example", "finding")])
    # malformed and local-rule scenarios carry their own expected reasons
    checked = 0
    for sc in data["scenarios"]:
        if sc["kind"] not in ("malformed", "local_rules"):
            continue
        out = by_name[sc["name"]]
        for name, (verdict, reason) in sc["expect"]["verdicts"].items():
            en = _names_to_ids(sc, out)[name]
            assert (en["verdict"], en["reason"]) == (verdict, reason), (sc["name"], name, en, verdict, reason)
            checked += 1
    print("ok   %d malformed and local-rule vectors give exactly the expected verdict and reason" % checked)
    labels = {i["label"]: i["node_id"] for i in data["identities"]}
    n_duel = 0
    for sc in data["scenarios"]:           # mutual_removal reports of one person against themselves (D-20)
        if sc["kind"] != "local_rules" or "duel_reports" not in sc["expect"]:
            continue
        out = by_name[sc["name"]]
        ids = {name: en["id"] for name, en in _names_to_ids(sc, out).items()}
        want = [{"events": sorted(ids[n] for n in d["events"]), "kind": "mutual_removal",
                 "members": sorted(labels[m] for m in d["members"]), "senior": sorted(ids[n] for n in d["senior"])}
                for d in sc["expect"]["duel_reports"]]
        got = [c for c in out["reports"]["conflict"] if c["kind"] == "mutual_removal"]
        assert got == want, (sc["name"], got, want)
        fin = sc["expect"]["final"]
        assert out["members"] == sorted(labels[m] for m in fin["members"]) and out["admins"] == sorted(labels[m] for m in fin["admins"]), (sc["name"], "final state")
        n_duel += 1
    print("ok   %d mutual pairs of one person with themselves: report members listed twice, senior only when the ranks differ" % n_duel)
    for sc in data["scenarios"]:           # section 10 (S-30): a copy that fails its signature never claims the id
        if sc["kind"] == "local_rules" and "same_id_accepted" in sc["expect"]:
            out = by_name[sc["name"]]
            digests = {a["acc_digest"] for a in out["arrivals"] if a["n_accepted"] > 0}
            batch = acc_digest({bytes.fromhex(en["id"]) for en in out["events"] if en["verdict"] == "accepted"})
            assert digests == {batch}, (sc["name"], "arrival orders disagree")
            assert len(out["arrivals"]) >= 2 and all(a["acc_digest"] == batch for a in out["arrivals"]), (sc["name"], "arrivals")
    print("ok   same-id copies (S-30): the genuine copy is accepted in every arrival order, the accepted set is identical")
    caps = [sc for sc in data["scenarios"] if sc["kind"] == "cap"]
    for sc in caps:
        out = run_scenario(sc)
        by = _names_to_ids(sc, out)
        for name, (verdict, reason) in sc["expect"]["verdicts"].items():
            assert (by[name]["verdict"], by[name]["reason"]) == (verdict, reason), (sc["name"], name, by[name])
    print("ok   cap scenarios (%d): 255 per author, 992 reserve, 1024 log" % len(caps))
    _selftest_properties(data)
    _selftest_mutation_rank(data)
    _selftest_mutation_rounds(data)
    print("self-test passed in %.1f s" % (__import__("time").time() - t0))


if __name__ == "__main__":
    here = os.path.dirname(os.path.abspath(__file__))
    docs = os.path.join(here, "..", "docs")
    args = [a for a in sys.argv[1:] if not a.startswith("-")]
    if "--self-test" in sys.argv[1:]:
        self_test(args[0] if args else None)
    else:
        in_path = args[0] if args else os.path.join(docs, "groups-membership-transcript-input.json")
        out_path = args[1] if len(args) > 1 else os.path.join(docs, "groups-membership-transcript-output.json")
        run_file(in_path, out_path)
        print("wrote", os.path.normpath(out_path))
