#!/usr/bin/env python3
"""Independent Python reference for signed group messages and retracts
(docs/group-messages-spec.md: section 2 exact format, 4 ordering/duplicates/equivocation, 5 signed retract,
6 hidden blocked authors, 8 single-item limits, 9 expiry/clock, 12 decisions OQ-1..OQ-10, and the 7 December 2026
reconciliation of section 13 (GM-R9 historical authority, GM-R11 distinct states) with owner decision D-41:
GM-Q3 (more than eight open membership branches or an ambiguous short tip prefix: a send or retract is deferred
with a reason, never eight arbitrary branches) and GM-Q4 (a delayed copy that is old or ambiguous once the local
suppression evidence is pruned is refused and reported as an unavailable gap, using a per-author watermark).
Written from the specification text only; no Rust source was read.
Standard library only. Ed25519, identities and the membership resolver are REUSED from
scripts/group_membership_reference.py (which extends scripts/identity_v2_reference.py); neither is changed.

Usage
  python3 scripts/group_message_reference.py                 # write docs/group-messages-transcript-output.json
  python3 scripts/group_message_reference.py INPUT [OUTPUT]
  python3 scripts/group_message_reference.py --check         # regenerate, compare with the committed output file,
                                                             # then run the self-tests (exit 1 on any difference)
  python3 scripts/group_message_reference.py --self-test     # only the self-tests (unit checks + step "expect"s)
The input is made by scripts/group_message_transcript_inputs.py. Both files are JSON written with sorted keys,
compact separators, ASCII only, lowercase hex, no floats, one final "\\n".

=== MODEL ============================================================================================
A scenario holds one group's membership log (hex wires of membership events, any order), the receiver's node id
("receiver", optional), the blocked node ids, and an ordered list of steps run against ONE `Store` (the node's
messages.json model). The membership layer is the existing reference (`group_membership_reference.resolve`).
View S(tips): the 8-byte prefixes in `log_tips` are matched against ALL held membership events (accepted, rejected
or waiting). Each prefix must match exactly one event ("unique prefix match"); the view is the parent-closed set of
those events (complete, checked ancestry required) resolved with the membership reference. The author's public
identity is taken from the create/add events inside that closed set ("exact keys"), never from the current list.

=== STEP OPS (input "steps": [{"op": ..., "expect": {...optional...}, ...}]) ===========================
  build        {name, signer, kind: message|retract, seq, seen: [hex16], log_tips: [hex8], salt: hex16,
                text_hex | target: hex32}                 -> exact bytes: M, text_commit, msg_id, fp, signature, wire, stub
  decode       {wire|ref, form: wire|stub, expected_group?: hex32, public_identity?: hex128}
                                                            -> strict decoding verdict and every field; signature check if identity given
  receive      {wire|ref}                                   -> a live/direct group item (message or retract) arriving at the store
  receive_stub {stub|stub_ref, retract|retract_ref}         -> a catch-up item `retracted_stub { stub, retract_wire }`
  plan_send    {author: hex32, kind, next_seq, target?, sign?: {signer, salt, text_hex}}
                                                            -> author side: choose seq/seen/log_tips; D-41 deferrals
  serve        {requester: hex32, msg_id: hex32}            -> catch-up responder: pre-join / eligibility / form to serve
  evict        {author: hex32, through_seq: int}            -> prune records of the author up to seq; raises the watermark
  forget       {msg_id: hex32}                              -> the app forgets a visible message: text and salt dropped, stub kept
  add_membership {events: [hex]}                            -> more membership events reach the node (buffered items can then be received again)
  set_blocked  {nodes: [hex32]}                             -> replace the personal block list
  gap_report   {unavailable?: [hex16], retries_exhausted?: bool}  -> GM-R11 states for cited fingerprints and sequences
  prefix_match {ids: [hex32], prefix: hex}                  -> unique | none | ambiguous (pure helper used for tip prefixes)

=== VERDICTS (receive / receive_stub) =================================================================
  malformed  strict decoding failed (section 2); no receipt; reason = a MALFORMED code (below)
  buffered   the cited view cannot be built yet: unknown_log_tip (no held event has the prefix; a membership event
             that waits for a missing parent is not held, so citing it is unknown too); no ID is claimed, no receipt
             (section 4 step 4, GM-R9)
  deferred   ambiguous_log_tip: a prefix matches more than one held event; no ID claimed, no receipt (GM-R9, D-41)
  invalid    author_unknown | bad_signature | author_not_member | retract_not_authorized | retract_target_not_message
             | target_mismatch (stub item); no ID claimed, no receipt
  refused    unavailable_gap (seq at or below the author's watermark and not held; D-41 GM-Q4; reported as group_msg_gap)
             | pending_retracts_full (64 pending retracts); no receipt
  ignored    fork_limit: a third distinct valid item for one (author, seq); not stored; transport receipt sent
  duplicate  same_msg_id already held; nothing stored again, no app event, the pairwise receipt is sent again
  accepted   state: visible | hidden_stub (blocked author) | pre_join_marker | retracted_on_arrival |
             retract_applied | retract_recorded | retract_early | retract_pending | retracted_stub_stored
             "fork": true when it is the second distinct valid item for its (author, seq) (conflict author_fork reported)

MALFORMED codes (decode order = byte order; the first failing check wins)
  too_short (< 83 bytes: header through n_seen), bad_version, bad_kind, zero_group_id, zero_author, wrong_group,
  zero_seq, too_many_seen (n_seen > 4), bad_length (bytes end before a field does), seen_unsorted (not strictly
  ascending, duplicates included), bad_log_tips_count (0 or > 8), log_tips_unsorted, stub_not_message (stub form with
  kind 0x02), zero_target (retract), empty_text, text_too_long (> 512), trailing_bytes, bad_utf8, nul_in_text,
  text_commit_mismatch, retract_wire_not_retract (receive_stub only).

Every decision the specification text leaves open is a "reading" (READINGS below). A step that depends on one lists
its keys in "readings"; the scenario's "spec_reading" joins the texts (null when none).
"""
import hashlib, json, os, sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import group_membership_reference as GM  # noqa: E402  (Ed25519, Identity, membership events and RESOLVE)
import identity_v2_reference as idv2  # noqa: E402

# ======================================================================================================
# Constants (section 2, 4, 5, 8)
# ======================================================================================================
VERSION = 2
MESSAGE, RETRACT = 1, 2
KIND_NAME = {MESSAGE: "message", RETRACT: "retract"}
MAX_SEEN, MAX_TIPS, TIP_PREFIX, SEEN_LEN = 4, 8, 8, 16
MAX_TIP_TRIALS = 16            # spec section 13 "Step 2 as built": trial resolutions the send's tip selection may spend
MAX_TEXT, SALT_LEN = 512, 16
MAX_FORKS = 2                  # section 4: at most 2 distinct valid items per (author, seq)
MAX_PENDING_RETRACTS = 64      # section 5 / GM-R11: a partition inside the 256 stub/tombstone budget
DOMAIN_SIG = b"pathweft/group-msg/v2"            # Identity::sign appends the \0
DOMAIN_ID = b"pathweft/group-msg-id/v2\0"
DOMAIN_TEXT = b"pathweft/group-msg-text/v2\0"
ZERO32 = bytes(32)
IN_FORMAT = "pathweft-group-message-transcript-input/1"
OUT_FORMAT = "pathweft-group-message-transcript-output/1"

READINGS = {
    "view_closure": "S(M.log_tips) is the state of the parent-closed set made of the cited events themselves "
                    "(section 4 step 5 says 'ancestors of M.log_tips'; the cited events are included, otherwise a "
                    "tip's own add or remove would never count).",
    "tips_not_antichain": "A receiver does not require the cited tips to be childless or independent of each other; "
                          "extra ancestors in the list change nothing because the view is a closure.",
    "check_order": "Check order: strict decoding, view of the cited tips (unknown/ambiguous/incomplete), author identity "
                   "in that view, Ed25519 signature, author accepted member in that view, duplicate, retract authority, "
                   "watermark, fork cap, pending cap. Scenarios have one defect each so the order only matters for the "
                   "reason code of a multi-defect item.",
    "ambiguous_receive_is_deferred": "On the receiving side an ambiguous tip prefix gets the same 'deferred' verdict as "
                                     "D-41 gives a send (no ID claimed, no receipt); the spec only says 'missing or ambiguous evidence claims no message ID and gets no receipt'.",
    "retract_of_retract": "A retract whose held target is itself a retract is invalid (retract_target_not_message): section 5 retracts 'the retracted message'.",
    "by_admin": "by_admin is true when the retract's author differs from the target's author (the admin used admin authority); "
                "an admin retracting their own message is a self-retract (by_admin false).",
    "blocked_actor": "A retract signed by a blocked author is applied (section 6) but the app event hides the actor (by = null, GM-R6).",
    "no_event_unseen_target": "group_msg_retracted is emitted only when the app had been shown the target; a hidden, pre-join or never-held target produces no app event.",
    "fork_ignored_receipt": "The third distinct valid item for one (author, seq) is ignored (not stored) but the transport receipt is still sent, "
                            "so the sender stops retrying a valid copy; the spec says only 'ignoring further forks'.",
    "fork_includes_retracts": "A message and a retract of one author with the same seq are an equivocation too (seq is per author, "
                              "across both kinds, section 2); both count towards the 2-item cap.",
    "pre_join_marker": "A valid item whose own cited view does not contain the receiver is not shown to apps: it is kept as a "
                       "text-free pre-join boundary marker (Decision 4). This marker is the only proof of a pre-join boundary "
                       "the requester can hold, because responders answer 'unavailable' identically for pre-join, pruned and unknown items.",
    "pre_join_only_messages": "Pre-join markers are made for messages only; a retract is always judged by its own view.",
    "watermark_meaning": "The per-author watermark is the highest sequence whose record evidence was pruned (evict). "
                         "An item at or below it that is not held is refused and reported as an unavailable gap (D-41 GM-Q4); "
                         "an item that is still held is a duplicate. Everything above it is judged normally.",
    "reserved_unused": "A missing sequence s of author A is a reserved unused sequence when a held item X of A (seq above s) cites in its "
                       "'seen' the fingerprint of a held own item Y (seq below s): an honest author always keeps their own latest tip in 'seen', "
                       "so an own item between Y and X cannot exist. It is evidence from an honest author, not a proof against a dishonest one.",
    "seen_graph": "The author's graph for choosing 'seen' holds every held message (visible, hidden, retracted, forgotten), every held retract "
                  "and every tombstone stub, but not pre-join markers. A tip is an item no other held item cites.",
    "tips_equivalent_selection": "The send cites the accepted open membership branches, plus the rejected (locally valid) events a receiver needs to "
                                 "resolve the same members, roles and admission events as everything the author holds (spec section 13, 'Step 2 as built'). "
                                 "Events that are not locally valid (invalid, or waiting for a missing parent) are never cited and never matter. More than "
                                 "eight accepted branches, or no equivalent set of at most eight tips within the trial limit, defers.",
    "waiting_events_are_not_held": "A membership event that waits for a missing parent is not held: a prefix that only it matches is an "
                                   "unknown log tip (buffered, no ID, no receipt), never an incomplete ancestry. Held events always have complete "
                                   "ancestry, so a view is never partial.",
    "retract_plan_authority": "A send-side retract by a non-admin needs a held target by the same author; with an unknown target "
                              "only an admin may retract (the early admin retract of section 5).",
    "hidden_not_serve": "A stub held only because of a personal block is never served; with a valid retract attached it is served as retracted_stub.",
    "serve_pre_join_rule": "Responder rule of section 4: requester currently an accepted member of the whole resolved log and an accepted member in S(X.log_tips); "
                           "both failures answer 'unavailable' (the internal reason is shown only for the transcript).",
    "stub_with_proof_is_early": "In a retracted_stub the signed stub proves who wrote the target, so a non-admin retract by that same author "
                                "is applied at once instead of waiting in pending_retracts.",
    "retained_copy": "Section 5 says a phone stops handing out the text of a retracted message at once, yet 'may keep its already-delivered copy until the person or app "
                     "forgets it'. Reading: the stored copy (salt and text) is kept, flagged beyond recall, never served and not shown as visible; forget erases it.",
    "stub_text_free_forms": "Hidden, forgotten and tombstoned records keep M||signature only (stub); salt, text_len and text are discarded.",
}


class Malformed(Exception):
    def __init__(self, reason):
        Exception.__init__(self, reason)
        self.reason = reason


# ======================================================================================================
# Section 2: exact encoding, identifiers, strict decoding
# ======================================================================================================
def text_commit_of(salt, text):
    return hashlib.sha256(DOMAIN_TEXT + salt + text).digest()


def msg_id_of(M):
    return hashlib.sha256(DOMAIN_ID + M).digest()


def encode_M(kind, group_id, author, seq, seen, log_tips, body, sent_at_ms=1):
    """The signed header M, exactly as the v2 layout: version, kind, group, author, seq, sent_at_ms, seen, tips, body."""
    return (bytes([VERSION, kind]) + group_id + author + seq.to_bytes(8, "big") + sent_at_ms.to_bytes(8, "big")
            + bytes([len(seen)]) + b"".join(seen) + bytes([len(log_tips)]) + b"".join(log_tips) + body)


def _check_fields(group_id, author, seq, seen, log_tips):
    if len(group_id) != 32 or group_id == ZERO32 or len(author) != 32 or author == ZERO32:
        raise ValueError("bad ids")
    if not 1 <= seq < 2 ** 64:
        raise ValueError("bad seq")
    if len(seen) > MAX_SEEN or any(len(s) != SEEN_LEN for s in seen) or any(a >= b for a, b in zip(seen, seen[1:])):
        raise ValueError("bad seen")
    if not 1 <= len(log_tips) <= MAX_TIPS or any(len(t) != TIP_PREFIX for t in log_tips) \
            or any(a >= b for a, b in zip(log_tips, log_tips[1:])):
        raise ValueError("bad log_tips")


def build_message(signer, group_id, seq, seen, log_tips, salt, text, sent_at_ms=1):
    """wire = M || signature || salt || text_len (u16) || text   (honest author; rules of section 2 enforced)."""
    _check_fields(group_id, signer.node_id, seq, seen, log_tips)
    if len(salt) != SALT_LEN or not 1 <= len(text) <= MAX_TEXT:
        raise ValueError("bad salt/text")
    text.decode("utf-8")
    if b"\x00" in text:
        raise ValueError("NUL")
    M = encode_M(MESSAGE, group_id, signer.node_id, seq, seen, log_tips, text_commit_of(salt, text), sent_at_ms)
    return M + signer.sign(DOMAIN_SIG, M) + salt + len(text).to_bytes(2, "big") + text


def build_retract(signer, group_id, seq, seen, log_tips, target, sent_at_ms=1):
    """wire = M || signature (kind 0x02, body = target_msg_id)."""
    _check_fields(group_id, signer.node_id, seq, seen, log_tips)
    if len(target) != 32 or target == ZERO32:
        raise ValueError("bad target")
    M = encode_M(RETRACT, group_id, signer.node_id, seq, seen, log_tips, target, sent_at_ms)
    return M + signer.sign(DOMAIN_SIG, M)


class Item:
    """A structurally valid signed item (signature NOT yet checked). `form` is 'wire' or 'stub'."""
    __slots__ = ("wire", "form", "M", "sig", "kind", "group_id", "author", "seq", "seen", "log_tips", "text_commit",
                 "target", "salt", "text", "msg_id", "fp")

    def stub_bytes(self):
        return self.M + self.sig


def decode(wire, form="wire", expected_group=None):
    """Strict decoding of section 2 (raises Malformed). form='stub' decodes the text-free M||signature of a message
    (allowed only inside retracted_stub). The Ed25519 signature is not checked here."""
    wire = bytes(wire)
    n = len(wire)
    if n < 83:
        raise Malformed("too_short")
    if wire[0] != VERSION:
        raise Malformed("bad_version")
    kind = wire[1]
    if kind not in KIND_NAME:
        raise Malformed("bad_kind")
    gid, author = wire[2:34], wire[34:66]
    if gid == ZERO32:
        raise Malformed("zero_group_id")
    if author == ZERO32:
        raise Malformed("zero_author")
    if expected_group is not None and gid != expected_group:
        raise Malformed("wrong_group")
    seq = int.from_bytes(wire[66:74], "big")
    if seq == 0:
        raise Malformed("zero_seq")
    _sent_at_ms = int.from_bytes(wire[74:82], "big")
    ns = wire[82]
    if ns > MAX_SEEN:
        raise Malformed("too_many_seen")
    pos = 83
    if n < pos + SEEN_LEN * ns + 1:
        raise Malformed("bad_length")
    seen = [wire[pos + SEEN_LEN * i: pos + SEEN_LEN * (i + 1)] for i in range(ns)]
    if any(seen[i] >= seen[i + 1] for i in range(ns - 1)):
        raise Malformed("seen_unsorted")
    pos += SEEN_LEN * ns
    nt = wire[pos]
    if nt == 0 or nt > MAX_TIPS:
        raise Malformed("bad_log_tips_count")
    pos += 1
    if n < pos + TIP_PREFIX * nt:
        raise Malformed("bad_length")
    tips = [wire[pos + TIP_PREFIX * i: pos + TIP_PREFIX * (i + 1)] for i in range(nt)]
    if any(tips[i] >= tips[i + 1] for i in range(nt - 1)):
        raise Malformed("log_tips_unsorted")
    pos += TIP_PREFIX * nt
    if form == "stub" and kind != MESSAGE:
        raise Malformed("stub_not_message")
    if n < pos + 32:
        raise Malformed("bad_length")
    body = wire[pos:pos + 32]
    pos += 32
    it = Item()
    it.wire, it.form, it.M, it.kind = wire, form, wire[:pos], kind
    it.group_id, it.author, it.seq, it.seen, it.log_tips = gid, author, seq, seen, tips
    it.text_commit = it.target = it.salt = it.text = None
    if kind == RETRACT:
        if body == ZERO32:
            raise Malformed("zero_target")
        it.target = body
    else:
        it.text_commit = body
    if n < pos + 64:
        raise Malformed("bad_length")
    it.sig = wire[pos:pos + 64]
    pos += 64
    if form == "stub" or kind == RETRACT:
        if n > pos:
            raise Malformed("trailing_bytes")
    else:
        if n < pos + SALT_LEN + 2:
            raise Malformed("bad_length")
        salt = wire[pos:pos + SALT_LEN]
        tl = int.from_bytes(wire[pos + SALT_LEN:pos + SALT_LEN + 2], "big")
        if tl == 0:
            raise Malformed("empty_text")
        if tl > MAX_TEXT:
            raise Malformed("text_too_long")
        pos += SALT_LEN + 2
        if n < pos + tl:
            raise Malformed("bad_length")
        if n > pos + tl:
            raise Malformed("trailing_bytes")
        text = wire[pos:pos + tl]
        try:
            text.decode("utf-8")
        except UnicodeDecodeError:
            raise Malformed("bad_utf8")
        if b"\x00" in text:
            raise Malformed("nul_in_text")
        if text_commit_of(salt, text) != it.text_commit:
            raise Malformed("text_commit_mismatch")
        it.salt, it.text = salt, text
    it.msg_id = msg_id_of(it.M)
    it.fp = it.msg_id[:16]
    return it


def signature_valid(item, public_identity):
    """Ed25519 check of `item` under the 64-byte public identity; the identity must also hash to the author node id."""
    return (len(public_identity) == 64 and GM.node_id_of(public_identity) == item.author
            and GM.verify_domain(public_identity, DOMAIN_SIG, item.M, item.sig))


# ======================================================================================================
# Membership views (GM-R9)
# ======================================================================================================
class View:
    def __init__(self, status, **kw):
        self.status = status
        self.members, self.identities, self.tips = {}, {}, []
        self.__dict__.update(kw)


def prefix_matches(ids, prefix):
    return [i for i in ids if i.startswith(prefix)]


def match_state(ids, prefix):
    m = prefix_matches(ids, prefix)
    return "none" if not m else ("unique" if len(m) == 1 else "ambiguous")


class Membership:
    """The held membership events of one group (any order) resolved with the membership reference."""

    def __init__(self, group_id, wires):
        self.gid, self.wires = group_id, list(wires)
        held, copies, self.index = {}, {}, []
        for i, w in enumerate(wires):
            try:
                e = GM.decode(w)
            except GM.Malformed as m:
                self.index.append({"index": i, "id": None, "verdict": "malformed", "reason": m.reason})
                continue
            self.index.append({"index": i, "id": e.id.hex(), "verdict": None, "reason": None})
            cs = copies.setdefault(e.id, [])
            if all(c.wire != w for c in cs):
                cs.append(e)
            held.setdefault(e.id, e)
        self.res = GM.resolve(held, group_id, copies) if held else None
        self.held = dict(self.res.held) if self.res else {}
        self.final = dict(self.res.members) if self.res else {}
        self._views = {}
        for en in self.index:
            if en["id"] is not None:
                v, r = self.res.verdict[bytes.fromhex(en["id"])]
                en["verdict"], en["reason"] = v, r

    def checked(self):
        """Ids of held events whose whole ancestry is held (verdict not buffered)."""
        return [i for i in self.held if self.res.verdict[i][0] != "buffered"]

    def closure(self, tips):
        seen, stack, missing = set(), list(tips), set()
        while stack:
            i = stack.pop()
            if i in seen:
                continue
            seen.add(i)
            for p in self.held[i].parents:
                if p in self.held:
                    stack.append(p)
                else:
                    missing.add(p)
        return seen, missing

    def waiting_prefix(self, prefixes):
        """True when a cited prefix matches only a waiting (buffered) membership event."""
        held = set(self.checked())
        return any(not prefix_matches(sorted(held), p) and prefix_matches(sorted(self.held), p) for p in prefixes)

    def view(self, prefixes):
        ids = sorted(self.checked())
        states = [match_state(ids, p) for p in prefixes]
        if "ambiguous" in states:
            return View("ambiguous_log_tip")
        if "none" in states:
            return View("unknown_log_tip")
        tips = [prefix_matches(ids, p)[0] for p in prefixes]
        closed, missing = self.closure(tips)
        assert not missing, "checked events have complete ancestry"   # a partial view is never built
        key = frozenset(closed)
        hit = self._views.get(key)
        if hit is None:
            sub = GM.resolve({i: self.held[i] for i in closed}, self.gid, {i: [self.held[i]] for i in closed})
            ident = {}
            for i in closed:
                e = self.held[i]
                if e.type == GM.CREATE:
                    ident[e.author] = e.creator_identity
                elif e.type == GM.ADD:
                    ident[e.new_node] = e.identity
            hit = self._views[key] = View("ok", members=dict(sub.members), identities=ident, closed=closed)
        v = View("ok", members=hit.members, identities=hit.identities, closed=hit.closed)
        v.tips = tips
        return v

    # ---- the author's tip selection (spec section 13, "Step 2 as built") -------------------------------------
    def _state(self, res):
        """(members {node: is_admin}, admission {node: event id}) after replaying the accepted events of `res` in canonical order."""
        st, admitted = GM.State(), {}
        for eid in res.ev.canonical:
            before = set(st.members)
            st.apply(res.held[eid])
            for k in set(st.members) - before:
                admitted[k] = eid
            for k in before - set(st.members):
                admitted.pop(k, None)
        return dict(st.members), admitted

    def _trial(self, ids):
        sub = GM.resolve({i: self.held[i] for i in ids}, self.gid, {i: [self.held[i]] for i in ids})
        members, admitted = self._state(sub)
        return sub.acc, members, admitted

    def _ancestry(self, i):
        seen, stack = set(), list(self.held[i].parents)
        while stack:
            p = stack.pop()
            if p not in seen:
                seen.add(p)
                if p in self.held:
                    stack.extend(self.held[p].parents)
        return seen

    def _closure_of(self, accepted, extra):
        closure = set(accepted)
        for i in extra:
            if i not in closure:
                closure.add(i)
                closure |= self._ancestry(i)
        return closure

    def _maximal(self, ids):
        ids = set(ids)
        return ids - {p for i in ids for p in self.held[i].parents}

    def select_tips(self):
        """The author's membership tips: (status, tip ids, extra). status: ok | empty | too_many | no_equivalent_tips;
        extra: the accepted open branch count (too_many), or the rejected events kept (ok). Mirrors core `History::select_tips`:
        1. the accepted open branches; 2. if no locally valid event is rejected, done; 3. one trial of the accepted set against the
        full held set (members, roles, admission events); 4. if it differs, the rejected events below the events the two disagree
        on (restrictions that shield first) are thinned out ddmin-style to a set that still resolves the same; 5. at most
        MAX_TIP_TRIALS trials, at most eight tips."""
        if not self.res:
            return "empty", [], None
        accepted = set(self.res.acc)
        if not accepted:
            return "empty", [], None
        universe = set(self.checked())
        hidden = {i for i in universe if self.res.verdict[i][0] == "rejected"}      # locally valid, not accepted
        cited = sorted(self._maximal(accepted))
        if len(cited) > MAX_TIPS:
            return "too_many", [], len(cited)
        kept, trials = [], 0
        if hidden:
            full_members, full_admitted = self._state(self.res)
            def same(state):
                return state[1] == full_members and state[2] == full_admitted
            acc, members, admitted = self._trial(accepted)
            trials = 1
            if not same((acc, members, admitted)):
                children = {}
                for i in universe:
                    for p in self.held[i].parents:
                        children.setdefault(p, []).append(i)

                def below(start):
                    seen, stack = set(), list(start)
                    while stack:
                        i = stack.pop()
                        for c in children.get(i, ()):
                            if c not in seen:
                                seen.add(c)
                                stack.append(c)
                    return seen
                off = acc ^ accepted
                below_off, below_wrong = below(off), below(accepted - acc)
                reciprocal = {(self.held[i].author, self.held[i].target) for i in acc
                              if self.held[i].type in (GM.REMOVE, GM.DEMOTE)}
                tiers = ([], [], [])
                for i in sorted(below_off):
                    if i not in hidden:
                        continue
                    e = self.held[i]
                    if e.type in (GM.REMOVE, GM.DEMOTE):
                        tier = 0 if i in below_wrong and (e.target, e.author) in reciprocal else 1
                    else:
                        tier = 2
                    tiers[tier].append(i)
                pool = tiers[2] + tiers[1] + tiers[0]              # thinned from the front: the likeliest junk first
                kept = list(pool)
                equal = False
                if kept:
                    trials += 1
                    equal = same(self._trial(self._closure_of(accepted, kept)))
                if not equal:
                    rest = set(pool)
                    kept = [i for i in sorted(hidden) if i not in rest] + pool     # every locally valid event: equivalent without a trial
                granularity = 2
                while kept and trials < MAX_TIP_TRIALS:
                    size = -(-len(kept) // granularity)
                    dropped = False
                    for start in range(0, len(kept), size):
                        if trials >= MAX_TIP_TRIALS:
                            break
                        end = min(start + size, len(kept))
                        if end - start == len(kept):
                            continue
                        rest = kept[:start] + kept[end:]
                        trials += 1
                        if same(self._trial(self._closure_of(accepted, rest))):
                            kept, granularity, dropped = rest, max(granularity - 1, 2), True
                            break
                    if not dropped:
                        if size == 1:
                            break
                        granularity = min(granularity * 2, len(kept))
                cited = sorted(self._maximal(self._closure_of(accepted, kept)))
                if len(cited) > MAX_TIPS:
                    return "no_equivalent_tips", [], None
        return "ok", cited, sorted(kept)

    def verify_header(self, it):
        """(verdict, reason, view): view of the cited tips, author identity, Ed25519 signature, author accepted member."""
        v = self.view(it.log_tips)
        if v.status == "unknown_log_tip":
            return "buffered", "unknown_log_tip", v
        if v.status == "ambiguous_log_tip":
            return "deferred", "ambiguous_log_tip", v
        pub = v.identities.get(it.author)
        if pub is None:
            return "invalid", "author_unknown", v
        if not GM.verify_domain(pub, DOMAIN_SIG, it.M, it.sig):
            return "invalid", "bad_signature", v
        if it.author not in v.members:
            return "invalid", "author_not_member", v
        return "ok", None, v


# ======================================================================================================
# The message store (messages.json model): receive, ordering, duplicates, retract, blocking, watermark
# ======================================================================================================
class Rec:
    def __init__(self, item, status, stored):
        self.item, self.status, self.stored = item, status, stored      # stored: bytes kept (full wire or stub)
        self.retract_wire = self.retract_id = self.retracted_by = None
        self.by_admin = False
        self.beyond_recall = False
        self.has_text = status == "visible"     # the full wire (salt and text) is still stored
        self.applied = None        # retract records: "author" | "admin" | "early" | "pending" | "recorded"
        self.target_known = False


class Store:
    def __init__(self, membership, receiver=None, blocked=()):
        self.m, self.me, self.blocked = membership, receiver, set(blocked)
        self.recs = {}
        self.slots = {}            # (author, seq) -> [msg_id, ...]
        self.wm = {}               # author -> watermark seq
        self.pending = []          # msg_ids of pending retract records, arrival order
        self.early = {}            # target msg_id -> msg_id of the admin (or proven) retract held before the target
        self.events, self.readings = [], set()

    # ---- helpers -------------------------------------------------------------------------------
    def _begin(self):
        self.events, self.readings = [], set()

    def _res(self, verdict, reason, it, receipt=False, state=None, **extra):
        r = {"verdict": verdict, "reason": reason, "receipt": receipt,
             "msg_id": it.msg_id.hex() if it is not None else None,
             "fp": it.fp.hex() if it is not None else None,
             "kind": KIND_NAME[it.kind] if it is not None else None,
             "author": it.author.hex() if it is not None else None,
             "seq": it.seq if it is not None else None,
             "state": state,
             "held": bool(it is not None and it.msg_id in self.recs),
             "events": list(self.events), "readings": sorted(self.readings)}
        r.update(extra)
        return r

    def _slot_insert(self, it):
        self.slots.setdefault((it.author, it.seq), []).append(it.msg_id)

    def _check_gate(self, it):
        """watermark then fork cap; returns a result dict to stop, or (None, is_fork)."""
        if it.seq <= self.wm.get(it.author, 0):
            self.readings.add("watermark_meaning")
            self.events.append({"type": "group_msg_gap", "missing_fps": [it.fp.hex()],
                                "missing_seqs": [{"author": it.author.hex(), "seq": it.seq}], "why": "below_watermark"})
            return self._res("refused", "unavailable_gap", it), False
        slot = self.slots.get((it.author, it.seq), [])
        if len(slot) >= MAX_FORKS:
            self.readings.update(("fork_ignored_receipt",))
            return self._res("ignored", "fork_limit", it, receipt=True), False
        return None, len(slot) == 1

    def _fork_event(self, it):
        ids = sorted(self.slots[(it.author, it.seq)])
        self.events.append({"type": "conflict", "kind": "author_fork", "author": it.author.hex(), "seq": it.seq,
                            "msg_ids": [i.hex() for i in ids]})

    # ---- receive -------------------------------------------------------------------------------
    def receive(self, wire):
        self._begin()
        try:
            it = decode(wire, "wire", self.m.gid)
        except Malformed as e:
            return self._res("malformed", e.reason, None)
        self.readings.add("check_order")
        v, r, view = self.m.verify_header(it)
        if v != "ok":
            if r == "ambiguous_log_tip":
                self.readings.add("ambiguous_receive_is_deferred")
            if r == "unknown_log_tip" and self.m.waiting_prefix(it.log_tips):
                self.readings.add("waiting_events_are_not_held")
            return self._res(v, r, it)
        if it.kind == MESSAGE:
            return self._arrive(it, view, False)
        return self._admit_retract(it, view, None)

    def _arrive(self, it, view, stub_only):
        """A verified message (or tombstone stub) reaches the store."""
        if it.msg_id in self.recs:
            return self._res("duplicate", "same_msg_id", it, receipt=True, state=self.recs[it.msg_id].status)
        stop, fork = self._check_gate(it)
        if stop is not None:
            return stop
        blocked = it.author in self.blocked
        stub = it.stub_bytes()
        early_id = self.early.get(it.msg_id)
        pend = [p for p in self.pending if self.recs[p].item.target == it.msg_id]
        proven = [p for p in pend if self.recs[p].item.author == it.author]
        retracting = early_id is not None or bool(proven)
        if blocked:
            status, stored, state = "hidden", stub, "hidden_stub"
        elif self.me is not None and self.me not in view.members:
            self.readings.update(("pre_join_marker", "pre_join_only_messages"))
            status, stored, state = "pre_join", stub, "pre_join_marker"
        elif stub_only:
            status, stored, state = "retracted", stub, "retracted_stub_stored"
        elif retracting:
            status, stored, state = "retracted", stub, "retracted_on_arrival"
        else:
            status, stored, state = "visible", it.wire, "visible"
        rec = Rec(it, status, stored)
        self.recs[it.msg_id] = rec
        self._slot_insert(it)
        if fork:
            self._fork_event(it)
        if early_id is not None:
            self._apply(rec, self.recs[early_id])
            del self.early[it.msg_id]
        for rid in pend:
            R = self.recs[rid]
            self.pending.remove(rid)
            if R.item.author == it.author:
                R.applied, R.status = "author", "retract"
                if rec.retract_wire is None:
                    self._apply(rec, R)
            else:
                self._drop(R)
                self.events.append({"type": "pending_retract_discarded", "retract_msg_id": rid.hex(),
                                    "target": it.msg_id.hex()})
        if rec.status == "visible":
            self.events.append({"type": "group_msg_received", "msg_id": it.msg_id.hex(), "author": it.author.hex(),
                                "seq": it.seq})
        return self._res("accepted", None, it, receipt=True, state=state, fork=fork)

    def _drop(self, rec):
        del self.recs[rec.item.msg_id]
        s = self.slots.get((rec.item.author, rec.item.seq), [])
        if rec.item.msg_id in s:
            s.remove(rec.item.msg_id)
            if not s:
                del self.slots[(rec.item.author, rec.item.seq)]

    def _admit_retract(self, it, view, hint_author):
        if it.msg_id in self.recs:
            return self._res("duplicate", "same_msg_id", it, receipt=True, state=self.recs[it.msg_id].applied or self.recs[it.msg_id].status)
        T = self.recs.get(it.target)
        is_admin = view.members[it.author]
        if T is not None and T.item.kind == RETRACT:
            self.readings.add("retract_of_retract")
            return self._res("invalid", "retract_target_not_message", it)
        if T is not None:
            if it.author == T.item.author or is_admin:
                auth = "known"
            else:
                return self._res("invalid", "retract_not_authorized", it)
        elif is_admin:
            auth = "early"
        elif hint_author is not None and hint_author == it.author:
            self.readings.add("stub_with_proof_is_early")
            auth = "early"
        else:
            auth = "pending"
        stop, fork = self._check_gate(it)
        if stop is not None:
            return stop
        if auth == "pending" and len(self.pending) >= MAX_PENDING_RETRACTS:
            return self._res("refused", "pending_retracts_full", it)
        rec = Rec(it, "retract", it.wire)
        self.recs[it.msg_id] = rec
        self._slot_insert(it)
        if fork:
            self._fork_event(it)
        if auth == "known":
            applied = T.retract_wire is None
            if applied:
                self._apply(T, rec)
            rec.applied = "admin" if (it.author != T.item.author) else "author"
            state = "retract_applied" if applied else "retract_recorded"
        elif auth == "early":
            rec.applied = "early"
            if it.target in self.early:
                state = "retract_recorded"
            else:
                self.early[it.target] = it.msg_id
                state = "retract_early"
        else:
            rec.applied, rec.status = "pending", "retract_pending"
            self.pending.append(it.msg_id)
            state = "retract_pending"
        return self._res("accepted", None, it, receipt=True, state=state, fork=fork)

    def _apply(self, T, R):
        """Mark T retracted by the (already authorized) retract record R. Salt and text stop being served at once."""
        T.retract_wire, T.retract_id, T.retracted_by = R.item.wire, R.item.msg_id, R.item.author
        T.by_admin = R.item.author != T.item.author
        self.readings.add("by_admin")
        T.target_known = True
        if T.status == "visible":
            T.status, T.beyond_recall = "retracted", True        # the stored copy is kept (section 5 step 3), only not served or shown
            self.readings.add("retained_copy")
            blocked_actor = R.item.author in self.blocked
            if blocked_actor:
                self.readings.add("blocked_actor")
            self.events.append({"type": "group_msg_retracted", "target_msg_id": T.item.msg_id.hex(),
                                "by": None if blocked_actor else R.item.author.hex(), "by_admin": T.by_admin})
        else:
            self.readings.add("no_event_unseen_target")

    # ---- catch-up item with a retracted target ---------------------------------------------------
    def receive_stub(self, stub_wire, retract_wire):
        self._begin()
        try:
            st = decode(stub_wire, "stub", self.m.gid)
        except Malformed as e:
            return self._res("malformed", e.reason, None, which="stub")
        try:
            R = decode(retract_wire, "wire", self.m.gid)
        except Malformed as e:
            return self._res("malformed", e.reason, None, which="retract")
        if R.kind != RETRACT:
            return self._res("malformed", "retract_wire_not_retract", None, which="retract")
        self.readings.add("check_order")
        v, r, view_s = self.m.verify_header(st)
        if v != "ok":
            return self._res(v, r, st, which="stub")
        v, r, view_r = self.m.verify_header(R)
        if v != "ok":
            return self._res(v, r, R, which="retract")
        if R.target != st.msg_id:
            return self._res("invalid", "target_mismatch", R, which="retract")
        if R.author != st.author and not view_r.members[R.author]:
            return self._res("invalid", "retract_not_authorized", R, which="retract")
        if st.msg_id in self.recs:
            res = self._admit_retract(R, view_r, st.author)
            res["which"] = "retract"
            return res
        r1 = self._admit_retract(R, view_r, st.author)
        if r1["verdict"] != "accepted" and r1["verdict"] != "duplicate":
            r1["which"] = "retract"
            return r1
        self.readings.add("stub_text_free_forms")
        r2 = self._arrive(st, view_s, True)
        r2["which"] = "stub"
        r2["retract"] = {"verdict": r1["verdict"], "state": r1["state"], "msg_id": r1["msg_id"]}
        r2["events"] = list(self.events)
        return r2

    # ---- responder side of catch-up (section 4, Decision 4) -----------------------------------------
    def serve(self, requester, msg_id):
        self._begin()
        rec = self.recs.get(msg_id)
        self.readings.update(("serve_pre_join_rule",))
        out = {"result": "unavailable", "form": None, "internal_reason": None, "wire": None, "retract_wire": None}
        if rec is None or rec.item.kind != MESSAGE:
            out["internal_reason"] = "not_held"
        elif requester not in self.m.final:
            out["internal_reason"] = "requester_not_current_member"
        else:
            v = self.m.view(rec.item.log_tips)
            if v.status != "ok":
                out["internal_reason"] = "view_unavailable"
            elif requester not in v.members:
                out["internal_reason"] = "requester_not_member_at_view"
            elif rec.status == "pre_join":
                out["internal_reason"] = "pre_join_marker"
            elif rec.status == "visible":
                out.update(result="serve", form="message", wire=rec.stored.hex())
            elif rec.retract_wire is not None:
                out.update(result="serve", form="retracted_stub", wire=rec.item.stub_bytes().hex(),
                           retract_wire=rec.retract_wire.hex())
            else:
                self.readings.add("hidden_not_serve")
                out["internal_reason"] = "hidden_or_forgotten_stub_without_retract"
        out["events"], out["readings"] = list(self.events), sorted(self.readings)
        return out

    # ---- pruning, forgetting, blocking ------------------------------------------------------------------
    def evict(self, author, through_seq):
        self._begin()
        removed = []
        for rid in sorted(self.recs):
            rec = self.recs[rid]
            if rec.item.author == author and rec.item.seq <= through_seq:
                removed.append(rid.hex())
                if rid in self.pending:
                    self.pending.remove(rid)
                for tgt, eid in list(self.early.items()):
                    if eid == rid:
                        del self.early[tgt]
                self._drop(rec)
        self.wm[author] = max(self.wm.get(author, 0), through_seq)
        self.readings.add("watermark_meaning")
        return {"removed": removed, "watermark": self.wm[author], "readings": sorted(self.readings)}

    def forget(self, msg_id):
        """The person or app forgets a message: salt and text are erased, the stub (and any retract) stays."""
        self._begin()
        rec = self.recs.get(msg_id)
        if rec is None or not rec.has_text:
            return {"result": "no_text_held", "readings": []}
        if rec.status == "visible":
            rec.status = "forgotten"
        rec.stored, rec.has_text, rec.beyond_recall = rec.item.stub_bytes(), False, True
        self.readings.add("stub_text_free_forms")
        return {"result": "forgotten", "readings": sorted(self.readings)}

    @staticmethod
    def _reserved_unused(items, sq):
        by_fp = {i.fp: i for i in items}
        for x in items:
            if x.seq > sq:
                for f in x.seen:
                    y = by_fp.get(f)
                    if y is not None and y.seq < sq:
                        return True
        return False

    # ---- GM-R11: distinct states -----------------------------------------------------------------------
    def gap_report(self, unavailable=(), retries_exhausted=False):
        self._begin()
        unavailable = set(unavailable)
        held_fps = {rec.item.fp: rec for rec in self.recs.values()}
        cited = sorted({fp for rec in self.recs.values() for fp in rec.item.seen})
        refs, reported = [], []
        for fp in cited:
            rec = held_fps.get(fp)
            if rec is not None:
                state = {"visible": "held", "retracted": "retracted_stub", "hidden": "hidden_stub",
                         "forgotten": "forgotten_stub", "pre_join": "pre_join_boundary",
                         "retract": "held_retract", "retract_pending": "held_retract"}[rec.status]
            elif retries_exhausted and fp in unavailable:
                state = "reported_gap"
                reported.append(fp)
            else:
                state = "unresolved_gap"
            refs.append({"fp": fp.hex(), "state": state})
        authors = {}
        for a in sorted({r.item.author for r in self.recs.values()} | set(self.wm)):
            items = [r.item for r in self.recs.values() if r.item.author == a]
            held_seqs = sorted({i.seq for i in items})
            wm = self.wm.get(a, 0)
            top = max(held_seqs + [wm])
            gaps, reserved = [], []
            for sq in range(wm + 1, top + 1):
                if sq in held_seqs:
                    continue
                if self._reserved_unused(items, sq):
                    self.readings.add("reserved_unused")
                    reserved.append(sq)
                    continue
                gaps.append({"seq": sq, "state": "reported_gap" if retries_exhausted else "unresolved_gap"})
            hc = wm
            while (hc + 1) in held_seqs or (hc + 1) in reserved:
                hc += 1
            authors[a.hex()] = {"watermark": wm, "highest_contiguous": hc, "held_seqs": held_seqs,
                                "reserved_unused": reserved, "gaps": gaps}
        rep_seqs = [{"author": a, "seq": g["seq"]} for a, d in sorted(authors.items()) for g in d["gaps"]
                    if g["state"] == "reported_gap"]
        if reported or rep_seqs:
            self.events.append({"type": "group_msg_gap", "missing_fps": [f.hex() for f in reported],
                                "missing_seqs": rep_seqs})
        return {"cited": refs, "authors": authors, "events": list(self.events), "readings": sorted(self.readings)}

    # ---- author side: choose seq, seen, log_tips (section 2, D-41) ------------------------------------
    def plan_send(self, author, kind, next_seq, target=None):
        self._begin()
        out = {"verdict": None, "reason": None, "seq": next_seq, "seen": [], "log_tips": [], "open_branches": None}
        # membership tips: the accepted open branches plus the rejected events needed for the same view (spec section 13)
        self.readings.add("tips_equivalent_selection")
        status, tips, extra = self.m.select_tips()
        if status == "too_many":
            out.update(open_branches=extra, verdict="deferred", reason="too_many_open_branches")
            return self._plan_done(out)
        if status == "no_equivalent_tips":
            out.update(verdict="deferred", reason="no_equivalent_tips")
            return self._plan_done(out)
        if status == "empty":
            out.update(verdict="refused", reason="no_membership_view")
            return self._plan_done(out)
        out["open_branches"] = len(tips)
        prefixes = [t[:TIP_PREFIX] for t in tips]
        ids = sorted(self.m.checked())
        if any(len(prefix_matches(ids, p)) > 1 for p in prefixes):
            out.update(verdict="deferred", reason="ambiguous_log_tip")
            return self._plan_done(out)
        view = self.m.view(prefixes)
        if view.status != "ok" or author not in view.members:
            out.update(verdict="refused", reason="author_not_member_at_intended_view")
            return self._plan_done(out)
        if kind == RETRACT:
            T = self.recs.get(target)
            if not view.members[author]:
                self.readings.add("retract_plan_authority")
                if T is None:
                    out.update(verdict="refused", reason="retract_target_unknown_non_admin")
                    return self._plan_done(out)
                if T.item.author != author:
                    out.update(verdict="refused", reason="retract_not_authorized")
                    return self._plan_done(out)
        # seen: tips of the local message graph
        self.readings.add("seen_graph")
        graph = [r.item for r in self.recs.values() if r.status != "pre_join"]
        cited = {f for i in graph for f in i.seen}
        gt = sorted(i.fp for i in graph if i.fp not in cited)
        if len(gt) > MAX_SEEN:
            own = [i for i in graph if i.author == author]
            latest = max(own, key=lambda i: i.seq).fp if own else None
            if latest in gt:
                rest = [f for f in gt if f != latest][:MAX_SEEN - 1]
                gt = sorted(rest + [latest])
            else:
                gt = gt[:MAX_SEEN]
        out.update(verdict="ok", seen=[f.hex() for f in gt], log_tips=[p.hex() for p in prefixes])
        return self._plan_done(out)

    def _plan_done(self, out):
        out["readings"] = sorted(self.readings)
        return out

    # ---- snapshot ----------------------------------------------------------------------------------------
    def snapshot(self):
        recs = []
        for rid in sorted(self.recs):
            r = self.recs[rid]
            form = None
            if r.item.kind == MESSAGE:
                if r.status == "visible":
                    form = "message"
                elif r.retract_wire is not None:
                    form = "retracted_stub"
            recs.append({"msg_id": rid.hex(), "fp": r.item.fp.hex(), "kind": KIND_NAME[r.item.kind],
                         "author": r.item.author.hex(), "seq": r.item.seq, "status": r.status,
                         "app_visible": r.status == "visible", "has_text": r.has_text,
                         "stored_hex": r.stored.hex(), "serve_form": form,
                         "retracted_by": r.retracted_by.hex() if r.retracted_by else None,
                         "by_admin": r.by_admin if r.retracted_by else None,
                         "retract_id": r.retract_id.hex() if r.retract_id else None,
                         "beyond_recall": r.beyond_recall, "authority": r.applied})
        return {"records": recs, "pending_retracts": [p.hex() for p in self.pending],
                "early_retracts": {k.hex(): v.hex() for k, v in sorted(self.early.items())},
                "watermarks": {a.hex(): s for a, s in sorted(self.wm.items())},
                "blocked": sorted(b.hex() for b in self.blocked),
                "forks": [{"author": a.hex(), "seq": s, "msg_ids": sorted(i.hex() for i in ids)}
                          for (a, s), ids in sorted(self.slots.items()) if len(ids) > 1]}


# ======================================================================================================
# Transcript runner
# ======================================================================================================
def _hx(b):
    return b.hex() if b is not None else None


def item_fields(it):
    f = {"kind": KIND_NAME[it.kind], "group_id": it.group_id.hex(), "author": it.author.hex(), "seq": it.seq,
         "seen": [s.hex() for s in it.seen], "log_tips": [t.hex() for t in it.log_tips],
         "M": it.M.hex(), "signature": it.sig.hex(), "msg_id": it.msg_id.hex(), "fp": it.fp.hex(),
         "wire_len": len(it.wire)}
    if it.kind == MESSAGE:
        f["text_commit"] = it.text_commit.hex()
        f["stub"] = it.stub_bytes().hex()
        if it.form == "wire":
            f.update(salt=it.salt.hex(), text_len=len(it.text), text_hex=it.text.hex())
    else:
        f["target_msg_id"] = it.target.hex()
    return f


def run_scenario(sc, identities):
    gid = bytes.fromhex(sc["group_id"])
    mem = Membership(gid, [bytes.fromhex(h) for h in sc.get("membership", [])])
    st = Store(mem, bytes.fromhex(sc["receiver"]) if sc.get("receiver") else None,
               [bytes.fromhex(b) for b in sc.get("blocked", [])])
    named, steps, used = {}, [], set()
    mem_wires = [bytes.fromhex(h) for h in sc.get("membership", [])]

    def wire_of(step, key="wire", ref="ref"):
        return bytes.fromhex(step[key]) if key in step else named[step[ref]]

    for idx, step in enumerate(sc["steps"]):
        op = step["op"]
        out = {"i": idx, "op": op}
        if "name" in step:
            out["name"] = step["name"]
        if op == "build":
            signer = identities[step["signer"]]
            seen, tips = [bytes.fromhex(x) for x in step["seen"]], [bytes.fromhex(x) for x in step["log_tips"]]
            if step["kind"] == "message":
                w = build_message(signer, gid, step["seq"], seen, tips, bytes.fromhex(step["salt"]),
                                  bytes.fromhex(step["text_hex"]))
            else:
                w = build_retract(signer, gid, step["seq"], seen, tips, bytes.fromhex(step["target"]))
            named[step["name"]] = w
            it = decode(w, "wire", gid)
            out.update(item_fields(it))
            out["wire"] = w.hex()
            out["signature_valid"] = signature_valid(it, signer.public)
        elif op == "decode":
            w = wire_of(step)
            eg = bytes.fromhex(step["expected_group"]) if step.get("expected_group") else None
            try:
                it = decode(w, step.get("form", "wire"), eg)
            except Malformed as e:
                out.update(verdict="malformed", reason=e.reason, wire_len=len(w))
            else:
                out.update(verdict="decoded", reason=None)
                out.update(item_fields(it))
                if "public_identity" in step:
                    out["signature_valid"] = signature_valid(it, bytes.fromhex(step["public_identity"]))
        elif op == "receive":
            out.update(st.receive(wire_of(step)))
        elif op == "receive_stub":
            out.update(st.receive_stub(wire_of(step, "stub", "stub_ref"), wire_of(step, "retract", "retract_ref")))
        elif op == "plan_send":
            kind = RETRACT if step["kind"] == "retract" else MESSAGE
            target = bytes.fromhex(step["target"]) if step.get("target") else None
            p = st.plan_send(bytes.fromhex(step["author"]), kind, step["next_seq"], target)
            if p["verdict"] == "ok" and step.get("sign"):
                sg = step["sign"]
                signer = identities[sg["signer"]]
                seen, tips = [bytes.fromhex(x) for x in p["seen"]], [bytes.fromhex(x) for x in p["log_tips"]]
                if kind == MESSAGE:
                    w = build_message(signer, gid, p["seq"], seen, tips, bytes.fromhex(sg["salt"]), bytes.fromhex(sg["text_hex"]), 0)
                else:
                    w = build_retract(signer, gid, p["seq"], seen, tips, target, 0)
                it = decode(w, "wire", gid)
                p.update(wire=w.hex(), msg_id=it.msg_id.hex(), fp=it.fp.hex())
                if "name" in step:
                    named[step["name"]] = w
            out.update(p)
        elif op == "serve":
            out.update(st.serve(bytes.fromhex(step["requester"]), bytes.fromhex(step["msg_id"])))
        elif op == "evict":
            out.update(st.evict(bytes.fromhex(step["author"]), step["through_seq"]))
        elif op == "forget":
            out.update(st.forget(bytes.fromhex(step["msg_id"])))
        elif op == "add_membership":
            mem_wires += [bytes.fromhex(h) for h in step["events"]]
            st.m = Membership(gid, mem_wires)
            out.update(n_events=len(mem_wires), final_members=sorted(m.hex() for m in st.m.final), readings=[])
        elif op == "set_blocked":
            st.blocked = {bytes.fromhex(b) for b in step["nodes"]}
            out["blocked"] = sorted(step["nodes"])
            out["readings"] = []
        elif op == "gap_report":
            out.update(st.gap_report([bytes.fromhex(x) for x in step.get("unavailable", [])],
                                     step.get("retries_exhausted", False)))
        elif op == "prefix_match":
            ids = sorted(bytes.fromhex(x) for x in step["ids"])
            m = prefix_matches(ids, bytes.fromhex(step["prefix"]))
            out.update(result=match_state(ids, bytes.fromhex(step["prefix"])), matches=[x.hex() for x in m], readings=[])
        else:
            raise ValueError("unknown op " + op)
        used.update(out.get("readings", []))
        steps.append(out)
    res = {"name": sc["name"], "group_id": sc["group_id"],
           "membership": {"events": mem.index,
                          "final_members": sorted(m.hex() for m in mem.final),
                          "final_admins": sorted(m.hex() for m, a in mem.final.items() if a)},
           "steps": steps, "final": st.snapshot(),
           "spec_reading": " | ".join(READINGS[k] for k in sorted(used)) if used else None,
           "spec_reading_keys": sorted(used)}
    return res


def identities_of(data):
    return {i["label"]: GM.Identity(bytes.fromhex(i["seed"])) for i in data["identities"]}


def run_data(data):
    assert data["format"] == IN_FORMAT, "unexpected input format"
    ids = identities_of(data)
    for i in data["identities"]:       # the file must agree with the derivation
        assert ids[i["label"]].node_id.hex() == i["node_id"] and ids[i["label"]].public.hex() == i["public_identity"]
    return {"format": OUT_FORMAT, "scenarios": [run_scenario(sc, ids) for sc in data["scenarios"]]}


def dumps(obj):
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=True) + "\n"


# ======================================================================================================
# Self-tests
# ======================================================================================================
def _subset(expect, actual, path=""):
    """Every key of `expect` equals the same key of `actual` (dicts as subsets; lists need equal length, items as subsets)."""
    if isinstance(expect, dict):
        for k, v in expect.items():
            if k not in actual:
                return path + "/" + k + " missing"
            r = _subset(v, actual[k], path + "/" + k)
            if r:
                return r
        return None
    if isinstance(expect, list) and isinstance(actual, list):
        if len(expect) != len(actual):
            return "%s: expected %d items got %d" % (path, len(expect), len(actual))
        for i, (e, a) in enumerate(zip(expect, actual)):
            r = _subset(e, a, "%s[%d]" % (path, i))
            if r:
                return r
        return None
    return None if expect == actual else "%s: expected %r got %r" % (path, expect, actual)


def _unit_tests():
    idv2.self_check()
    # RFC 8032 section 7.1 TEST 1 (empty message)
    seed = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    sig = GM.ed25519_sign(seed, b"")
    assert sig.hex() == ("e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39"
                         "701cf9b46bd25bf5f0595bbe24655141438e7a100b"), "RFC 8032 TEST 1 signature"
    assert GM.ed25519_verify(GM.ed25519_public(seed), b"", sig)
    # layout of M written out by hand (independent of encode_M)
    g, a = bytes([0x11]) * 32, bytes([0x22]) * 32
    seen = [bytes([1]) * 16, bytes([2]) * 16]
    tip = bytes([0x33]) * 8
    commit = bytes([0x44]) * 32
    hand = ("02" "01" + "11" * 32 + "22" * 32 + "0000000000000005" + "0000000000000001" + "02" + "01" * 16 + "02" * 16 + "01" + "33" * 8
            + "44" * 32)
    assert encode_M(MESSAGE, g, a, 5, seen, [tip], commit).hex() == hand
    # text commit and message id definitions
    assert text_commit_of(b"\x01" * 16, b"hi") == hashlib.sha256(b"pathweft/group-msg-text/v2\0" + b"\x01" * 16 + b"hi").digest()
    M = bytes.fromhex(hand)
    assert msg_id_of(M) == hashlib.sha256(b"pathweft/group-msg-id/v2\0" + M).digest()
    # tip prefix matching is by unique prefix
    ids = sorted([bytes([1, 2, 3, 4, 5, 6, 7, 8]) + bytes(24), bytes([1, 2, 3, 4, 5, 6, 7, 8]) + bytes([9]) * 24, bytes([9]) * 32])
    assert match_state(ids, ids[0][:8]) == "ambiguous" and match_state(ids, bytes([9]) * 8) == "unique"
    assert match_state(ids, bytes([5]) * 8) == "none"
    # an ambiguous prefix defers a receive and a send through the real code paths (synthetic ids sharing 8 bytes;
    # a real collision would need about 2^32 membership events)
    class _E:
        parents = ()

    class _R:
        verdict = {}

    m = object.__new__(Membership)
    m.gid, m._views, m.final, m.index = bytes([7]) * 32, {}, {}, []
    i1, i2, i3 = bytes([1, 2, 3, 4, 5, 6, 7, 8]) + bytes(24), bytes([1, 2, 3, 4, 5, 6, 7, 8]) + bytes([9]) * 24, bytes([9]) * 32
    m.held = {i1: _E(), i2: _E(), i3: _E()}
    m.res = _R()
    m.res.verdict = {i: ("accepted", None) for i in m.held}
    m.res.acc = set(m.held)
    assert m.view([i1[:8]]).status == "ambiguous_log_tip" and m.view([bytes([5]) * 8]).status == "unknown_log_tip"
    assert Store(m).plan_send(bytes([3]) * 32, MESSAGE, 1)["reason"] == "ambiguous_log_tip"


def self_test(data=None, out=None):
    _unit_tests()
    if data is None:
        return
    out = out or run_data(data)
    problems = []
    for oc in out["scenarios"]:
        for so in oc["steps"]:
            if so["op"] in ("build", "decode") and "M" in so:       # re-derive the identifiers straight from the hex
                M = bytes.fromhex(so["M"])
                if hashlib.sha256(b"pathweft/group-msg-id/v2\0" + M).hexdigest() != so["msg_id"] or so["msg_id"][:32] != so["fp"]:
                    problems.append("%s step %d: msg_id/fp" % (oc["name"], so["i"]))
                if so["op"] == "build":
                    w = bytes.fromhex(so["wire"])
                    if so["signature_valid"] is not True or w[:len(M)] != M or w[len(M):len(M) + 64].hex() != so["signature"] \
                            or len(w) != so["wire_len"]:
                        problems.append("%s step %d: build" % (oc["name"], so["i"]))
                    if so["kind"] == "message":
                        text = bytes.fromhex(so["text_hex"])
                        if hashlib.sha256(b"pathweft/group-msg-text/v2\0" + bytes.fromhex(so["salt"]) + text).hexdigest() != so["text_commit"] \
                                or M[-32:].hex() != so["text_commit"] or len(w) != len(M) + 64 + 16 + 2 + len(text):
                            problems.append("%s step %d: text commit/length" % (oc["name"], so["i"]))
                    elif M[-32:].hex() != so["target_msg_id"] or len(w) != len(M) + 64:
                        problems.append("%s step %d: retract layout" % (oc["name"], so["i"]))
    for sc, oc in zip(data["scenarios"], out["scenarios"]):
        for step, so in zip(sc["steps"], oc["steps"]):
            if "expect" in step:
                r = _subset(step["expect"], so)
                if r:
                    problems.append("%s step %d (%s): %s" % (sc["name"], so["i"], step["op"], r))
        ef = dict(sc.get("expect_final", {}))
        by_id = {x["msg_id"]: x for x in oc["final"]["records"]}
        for mid, exp in ef.pop("record", {}).items():
            r = _subset(exp, by_id[mid]) if mid in by_id else "record %s not held" % mid[:8]
            if r:
                problems.append("%s final record: %s" % (sc["name"], r))
        if ef:
            r = _subset(ef, oc["final"])
            if r:
                problems.append("%s final: %s" % (sc["name"], r))
    if problems:
        raise AssertionError("self-test expectations failed:\n  " + "\n  ".join(problems))


def main(argv):
    here = os.path.dirname(os.path.abspath(__file__))
    root = os.path.dirname(here)
    default_in = os.path.join(root, "docs", "group-messages-transcript-input.json")
    default_out = os.path.join(root, "docs", "group-messages-transcript-output.json")
    args = [a for a in argv[1:] if not a.startswith("--")]
    flags = [a for a in argv[1:] if a.startswith("--")]
    in_path = args[0] if args else default_in
    out_path = args[1] if len(args) > 1 else default_out
    with open(in_path) as f:
        data = json.load(f)
    out = run_data(data)
    text = dumps(out)
    if "--self-test" in flags:
        self_test(data, out)
        print("self-test ok: %d scenarios" % len(out["scenarios"]))
        return 0
    if "--check" in flags:
        self_test(data, out)
        with open(out_path) as f:
            committed = f.read()
        if committed != text:
            print("DIFFERENT from committed output %s" % out_path)
            return 1
        print("check ok: output identical to %s (%d scenarios, %d bytes); self-test ok" % (out_path, len(out["scenarios"]), len(text)))
        return 0
    with open(out_path, "w") as f:
        f.write(text)
    print("wrote %s (%d scenarios)" % (out_path, len(out["scenarios"])))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
