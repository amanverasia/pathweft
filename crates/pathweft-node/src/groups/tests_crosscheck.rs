//! Cross-check of the Rust group message code against the independent Python reference
//! (E-7 group messages, build step 2; docs/group-messages-spec.md §11 item 8).
//!
//! The Python reference (`scripts/group_message_reference.py`) was written from the specification
//! alone and turns `docs/group-messages-transcript-input.json` into
//! `docs/group-messages-transcript-output.json`. This module replays every scenario of the input
//! through the Rust code and compares the result step by step:
//!
//! * `build` and `decode` run through `pathweft_core::group` (exact bytes, IDs, fingerprints,
//!   text commitments, signatures, decode refusals).
//! * `receive`, `receive_stub`, `evict`, `set_blocked` and `add_membership` drive the node's
//!   `MessageStore` exactly as the node does (`intake`, `intake_retracted_stub`, the membership
//!   evidence from the real `Group::intake`); `plan_send` runs `send_message` / `send_retract`
//!   on a scratch copy of the store.
//! * `serve` composes the catch-up eligibility rule from the node's own pieces (the resolved
//!   members, `Membership::view`, `MessageStore::served`): Rust has no function for the rule yet
//!   (catch-up is build step 4), so only the building blocks are compared.
//! * At the end of each scenario the stored records, watermarks, forks and pending retracts are
//!   compared with the Python snapshot.
//!
//! Nothing here changes behaviour. Every difference is collected (no panic on the first) and must
//! be listed in [`KNOWN`] with its class and reason, and every listed entry must still occur.
//! Classes: A = Rust wrong (fixed, so never listed), B = Python wrong (fixed), C = the specification
//! is ambiguous and the two sides read it differently, D = something Rust step 2 does not model
//! yet. Set `PATHWEFT_CROSSCHECK_REPORT=<file>` to write every difference as JSON.
use super::*;
use crate::groups::{GroupEvents, Now};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use pathweft_core::PublicKey;
use pathweft_core::group::{EventId, Header, HeaderBody, Item, Role, Stub};
use serde_json::{Value, json};
use std::path::PathBuf;
use uuid::Uuid;

const INPUT: &str = include_str!("../../../../docs/group-messages-transcript-input.json");
const OUTPUT: &str = include_str!("../../../../docs/group-messages-transcript-output.json");

// ---- the known differences -------------------------------------------------------------------

/// Where in a scenario a known difference sits.
#[derive(Clone, Copy)]
enum At {
    /// Any step, and the final snapshot.
    Any,
    Step(usize),
    /// Only the comparison of the final stored state.
    Final,
}

/// One difference the two implementations are known to have. `field` `"*"` matches every field
/// and a trailing `*` matches every field with that prefix. `class` is C (the specification is
/// ambiguous and the two sides read it differently) or D (Rust step 2 does not model it yet);
/// `key` names the reading (the Python reference's `reading_key` where it has one).
struct Known {
    scenario: &'static str,
    at: At,
    field: &'static str,
    class: char,
    key: &'static str,
    why: &'static str,
}

const KNOWN: &[Known] = &[
    Known {
        scenario: "view-tip-prefixes-unique-none-ambiguous",
        at: At::Step(0),
        field: "op not modelled: prefix_match",
        class: 'D',
        key: "prefix_match_helper",
        why: "A pure helper over raw IDs. Rust's `History::matching` takes real events; the ambiguous case (receive deferred, send deferred) is unit-tested with `with_prefix_len` in core `an_ambiguous_prefix_gives_no_view_and_defers_a_send` and node `tests_messages::an_ambiguous_prefix_gives_no_view_and_defers_a_send`; unique and none are every other receive here.",
    },
    Known {
        scenario: "view-tip-prefixes-unique-none-ambiguous",
        at: At::Step(1),
        field: "op not modelled: prefix_match",
        class: 'D',
        key: "prefix_match_helper",
        why: "A pure helper over raw IDs. Rust's `History::matching` takes real events; the ambiguous case (receive deferred, send deferred) is unit-tested with `with_prefix_len` in core `an_ambiguous_prefix_gives_no_view_and_defers_a_send` and node `tests_messages::an_ambiguous_prefix_gives_no_view_and_defers_a_send`; unique and none are every other receive here.",
    },
    Known {
        scenario: "view-tip-prefixes-unique-none-ambiguous",
        at: At::Step(2),
        field: "op not modelled: prefix_match",
        class: 'D',
        key: "prefix_match_helper",
        why: "A pure helper over raw IDs. Rust's `History::matching` takes real events; the ambiguous case (receive deferred, send deferred) is unit-tested with `with_prefix_len` in core `an_ambiguous_prefix_gives_no_view_and_defers_a_send` and node `tests_messages::an_ambiguous_prefix_gives_no_view_and_defers_a_send`; unique and none are every other receive here.",
    },
    Known {
        scenario: "view-tip-prefixes-unique-none-ambiguous",
        at: At::Step(3),
        field: "op not modelled: prefix_match",
        class: 'D',
        key: "prefix_match_helper",
        why: "A pure helper over raw IDs. Rust's `History::matching` takes real events; the ambiguous case (receive deferred, send deferred) is unit-tested with `with_prefix_len` in core `an_ambiguous_prefix_gives_no_view_and_defers_a_send` and node `tests_messages::an_ambiguous_prefix_gives_no_view_and_defers_a_send`; unique and none are every other receive here.",
    },
    Known {
        scenario: "retract-then-forget-erases-copy",
        at: At::Step(2),
        field: "op not modelled: forget",
        class: 'D',
        key: "per_message_forget",
        why: "No per-message forget in step 2 (step 2 report, known limits). Planned with the app operations (build step 6, `group_message_forget`). The steps after it are not compared.",
    },
    Known {
        scenario: "retract-then-forget-erases-copy",
        at: At::Final,
        field: "final snapshot not compared*",
        class: 'D',
        key: "per_message_forget",
        why: "The final stored state is not compared because forget did not run.",
    },
    Known {
        scenario: "forgotten-message-copy-is-duplicate",
        at: At::Step(1),
        field: "op not modelled: forget",
        class: 'D',
        key: "per_message_forget",
        why: "No per-message forget in step 2 (step 2 report, known limits). Planned with the app operations (build step 6, `group_message_forget`). The steps after it are not compared.",
    },
    Known {
        scenario: "forgotten-message-copy-is-duplicate",
        at: At::Any,
        field: "not compared after*",
        class: 'D',
        key: "per_message_forget",
        why: "Steps after the unmodelled forget are not compared.",
    },
    Known {
        scenario: "forgotten-message-copy-is-duplicate",
        at: At::Final,
        field: "final snapshot not compared*",
        class: 'D',
        key: "per_message_forget",
        why: "The final stored state is not compared because forget did not run.",
    },
    Known {
        scenario: "gap-states-of-held-stubs",
        at: At::Step(5),
        field: "op not modelled: forget",
        class: 'D',
        key: "per_message_forget",
        why: "No per-message forget in step 2 (step 2 report, known limits). Planned with the app operations (build step 6, `group_message_forget`). The steps after it are not compared.",
    },
    Known {
        scenario: "gap-states-of-held-stubs",
        at: At::Any,
        field: "not compared after*",
        class: 'D',
        key: "per_message_forget",
        why: "Steps after the unmodelled forget are not compared.",
    },
    Known {
        scenario: "gap-states-of-held-stubs",
        at: At::Final,
        field: "final snapshot not compared*",
        class: 'D',
        key: "per_message_forget",
        why: "The final stored state is not compared because forget did not run.",
    },
    Known {
        scenario: "serve-forgotten-message",
        at: At::Step(1),
        field: "op not modelled: forget",
        class: 'D',
        key: "per_message_forget",
        why: "No per-message forget in step 2 (step 2 report, known limits). Planned with the app operations (build step 6, `group_message_forget`). The steps after it are not compared.",
    },
    Known {
        scenario: "serve-forgotten-message",
        at: At::Any,
        field: "not compared after*",
        class: 'D',
        key: "per_message_forget",
        why: "Steps after the unmodelled forget are not compared.",
    },
    Known {
        scenario: "serve-forgotten-message",
        at: At::Final,
        field: "final snapshot not compared*",
        class: 'D',
        key: "per_message_forget",
        why: "The final stored state is not compared because forget did not run.",
    },
    Known {
        scenario: "retract-early-by-other-then-target",
        at: At::Step(1),
        field: "events.pending_retract_discarded",
        class: 'D',
        key: "app_events",
        why: "Python reports a `pending_retract_discarded` diagnostic when a waiting retract turns out to be by someone who did not write the target. The spec lists no such event and Rust has no event layer yet (build step 3 and later); the discard itself matches.",
    },
    Known {
        scenario: "blocked-admin-retract-still-applies",
        at: At::Step(1),
        field: "events",
        class: 'D',
        key: "blocked_actor",
        why: "Python hides a blocked retractor from the app event (`by` null, GM-R6). Rust has no app event layer yet; the store keeps the actor (the retract is applied and `by_admin` matches).",
    },
    Known {
        scenario: "watermark-per-author",
        at: At::Step(0),
        field: "watermark",
        class: 'D',
        key: "evict_through_sequence",
        why: "Python's `evict` prunes up to a sequence number and sets the watermark to it even when no record sat there (watermark 5 against 0). Rust raises a watermark only to the number of a record it removes. The test raises the floor after the step so later steps compare.",
    },
    Known {
        scenario: "watermark-late-retract-refused",
        at: At::Step(1),
        field: "watermark",
        class: 'D',
        key: "evict_through_sequence",
        why: "As above (watermark 3 against 1).",
    },
    Known {
        scenario: "gap-below-watermark-is-settled",
        at: At::Step(2),
        field: "watermark",
        class: 'D',
        key: "evict_through_sequence",
        why: "As above (watermark 2 against 1).",
    },
    Known {
        scenario: "gap-below-watermark-is-settled",
        at: At::Step(3),
        field: "gap states (not modelled)",
        class: 'D',
        key: "gap_states",
        why: "GM-R11 gap states (unresolved, reported, reserved-unused, highest contiguous) and the `group_msg_gap` event need the catch-up retry budget (build step 4); step 2 has only the watermark refusal.",
    },
    Known {
        scenario: "gap-pre-join-boundary-proven",
        at: At::Step(0),
        field: "state",
        class: 'D',
        key: "pre_join_marker",
        why: "A valid item whose own cited view excludes the receiver is kept by Python as a text-free pre-join marker. Rust has no such state (step 2 report: no pre-join boundary or gap-report states beyond the floor refusal) and stores an ordinary visible message.",
    },
    Known {
        scenario: "gap-pre-join-boundary-proven",
        at: At::Step(0),
        field: "events",
        class: 'D',
        key: "pre_join_marker",
        why: "Rust also announces the item (`group_msg_received`); Python never shows a pre-join marker to the app.",
    },
    Known {
        scenario: "gap-pre-join-boundary-proven",
        at: At::Step(2),
        field: "cited",
        class: 'D',
        key: "pre_join_marker",
        why: "The cited fingerprint is a `pre_join_boundary` in Python, a held message in Rust.",
    },
    Known {
        scenario: "gap-pre-join-boundary-proven",
        at: At::Final,
        field: "final.*",
        class: 'D',
        key: "pre_join_marker",
        why: "The stored record is a marker (no text, not visible, not served) in Python and a visible message in Rust.",
    },
    Known {
        scenario: "gap-unproven-citation-is-unresolved-then-reported",
        at: At::Step(2),
        field: "cited",
        class: 'D',
        key: "gap_states",
        why: "A citation that stays unheld after the retry budget is `reported_gap` in Python; Rust has no retry budget or gap report yet.",
    },
    Known {
        scenario: "gap-unproven-citation-is-unresolved-then-reported",
        at: At::Step(2),
        field: "gap states (not modelled)",
        class: 'D',
        key: "gap_states",
        why: "The `group_msg_gap` event for the reported gap.",
    },
    Known {
        scenario: "gap-reserved-unused-sequence",
        at: At::Step(2),
        field: "gap states (not modelled)",
        class: 'D',
        key: "gap_states",
        why: "Python's evidence-based reserved-unused sequence. Rust's `reserved_unused` lists only the owner's own unused numbers.",
    },
    Known {
        scenario: "gap-sequence-hole-without-evidence",
        at: At::Step(2),
        field: "gap states (not modelled)",
        class: 'D',
        key: "gap_states",
        why: "Sequence holes and the `group_msg_gap` event: no gap report in step 2.",
    },
    Known {
        scenario: "gap-sequence-hole-without-evidence",
        at: At::Step(3),
        field: "gap states (not modelled)",
        class: 'D',
        key: "gap_states",
        why: "Sequence holes and the `group_msg_gap` event: no gap report in step 2.",
    },
];

// ---- collected results -----------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Diff {
    scenario: String,
    step: Option<usize>,
    field: String,
    python: Value,
    rust: Value,
}

#[derive(Default)]
struct Report {
    diffs: Vec<Diff>,
    /// Python reason codes the Rust error type folds together (accepted as equal, listed for the report).
    notes: Vec<(String, Option<usize>, String)>,
    steps: usize,
    scenarios: usize,
}

fn identity_from(seed: [u8; 32]) -> Identity {
    Identity::from_seed(seed).unwrap()
}

fn now0() -> Now {
    Now {
        wall: None,
        start: Uuid::nil(),
        elapsed: 0,
    }
}

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("pw-xcheck-{}", Uuid::new_v4()));
        storage::private_directory(&path).unwrap();
        Self(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn hx(bytes: &[u8]) -> Value {
    json!(hex::encode(bytes))
}

fn unhex(value: &Value) -> Vec<u8> {
    hex::decode(value.as_str().expect("hex string")).expect("hex")
}

fn unhex32(value: &Value) -> [u8; 32] {
    unhex(value).try_into().expect("32 bytes")
}

fn node_of(value: &Value) -> NodeId {
    value.as_str().expect("node id").parse().expect("node id")
}

fn hx_list<const N: usize>(items: &[[u8; N]]) -> Value {
    Value::Array(items.iter().map(|item| hx(item)).collect())
}

/// The Python reason codes one `MessageError` stands for. Several Python codes fold into one
/// Rust variant (for example `too_short` and `bad_length`); the report lists those.
fn python_codes(error: MessageError) -> &'static [&'static str] {
    match error {
        MessageError::TooShort => &["too_short", "bad_length"],
        MessageError::Oversized => &["oversize"],
        MessageError::Version => &["bad_version"],
        MessageError::Kind => &["bad_kind"],
        MessageError::WrongKind => &["stub_not_message", "retract_wire_not_retract"],
        MessageError::ZeroGroup => &["zero_group_id"],
        MessageError::WrongGroup => &["wrong_group"],
        MessageError::ZeroAuthor => &["zero_author"],
        MessageError::ZeroSeq => &["zero_seq"],
        MessageError::TooManySeen => &["too_many_seen"],
        MessageError::SeenOrder => &["seen_unsorted"],
        MessageError::LogTipCount => &["bad_log_tips_count"],
        MessageError::LogTipOrder => &["log_tips_unsorted"],
        MessageError::TextLength => &["empty_text", "text_too_long"],
        MessageError::TextUtf8 => &["bad_utf8"],
        MessageError::TextNul => &["nul_in_text"],
        MessageError::TextCommit => &["text_commit_mismatch"],
        MessageError::ZeroTarget => &["zero_target"],
        MessageError::TrailingBytes => &["trailing_bytes"],
        MessageError::TargetMismatch => &["target_mismatch"],
        MessageError::Signing => &["signing"],
    }
}

// ---- the decoded item as the Python reference reports it ---------------------------------------

enum Decoded {
    Message(GroupMessage),
    Retract(Retract),
    Stub(Stub),
}

impl Decoded {
    fn signed(&self) -> &pathweft_core::group::Signed {
        match self {
            Self::Message(item) => item.signed(),
            Self::Retract(item) => item.signed(),
            Self::Stub(item) => item.signed(),
        }
    }

    fn wire_len(&self) -> usize {
        match self {
            Self::Message(item) => item.wire().len(),
            Self::Retract(item) => item.wire().len(),
            Self::Stub(item) => item.bytes().len(),
        }
    }

    /// The fields the Python `item_fields` reports.
    fn fields(&self) -> BTreeMap<&'static str, Value> {
        let signed = self.signed();
        let header: &Header = signed.header();
        let mut out = BTreeMap::new();
        out.insert(
            "kind",
            json!(match header.body {
                HeaderBody::Message { .. } => "message",
                HeaderBody::Retract { .. } => "retract",
            }),
        );
        out.insert("group_id", hx(&header.group));
        out.insert("author", hx(header.author.as_bytes()));
        out.insert("seq", json!(header.seq));
        out.insert("seen", hx_list(&header.seen));
        out.insert("log_tips", hx_list(&header.log_tips));
        out.insert("M", hx(signed.header_bytes()));
        out.insert("signature", hx(signed.signature()));
        out.insert("msg_id", hx(&signed.id()));
        out.insert("fp", hx(&signed.fingerprint()));
        out.insert("wire_len", json!(self.wire_len()));
        match header.body {
            HeaderBody::Message { text_commit } => {
                out.insert("text_commit", hx(&text_commit));
                out.insert("stub", hx(signed.bytes()));
            }
            HeaderBody::Retract { target } => {
                out.insert("target_msg_id", hx(&target));
            }
        }
        if let Self::Message(message) = self {
            out.insert("salt", hx(message.salt()));
            out.insert("text_len", json!(message.text().len()));
            out.insert("text_hex", hx(message.text().as_bytes()));
        }
        out
    }
}

// ---- identities --------------------------------------------------------------------------------

struct Ids {
    seeds: BTreeMap<String, [u8; 32]>,
    by_node: BTreeMap<NodeId, String>,
}

impl Ids {
    fn load(input: &Value) -> Self {
        let mut seeds = BTreeMap::new();
        let mut by_node = BTreeMap::new();
        for entry in input["identities"].as_array().unwrap() {
            let label = entry["label"].as_str().unwrap().to_owned();
            let seed = unhex32(&entry["seed"]);
            let identity = identity_from(seed);
            // The input file must agree with Rust's own derivation of the identity from its seed.
            assert_eq!(
                identity.id().to_string(),
                entry["node_id"].as_str().unwrap(),
                "node id of {label}"
            );
            assert_eq!(
                hex::encode(identity.public_key().to_bytes()),
                entry["public_identity"].as_str().unwrap(),
                "public identity of {label}"
            );
            by_node.insert(identity.id(), label.clone());
            seeds.insert(label, seed);
        }
        Self { seeds, by_node }
    }

    fn by_label(&self, label: &str) -> Identity {
        identity_from(self.seeds[label])
    }

    fn by_node(&self, node: NodeId) -> Option<Identity> {
        self.by_node.get(&node).map(|label| self.by_label(label))
    }
}

// ---- what Rust says about one received item, in the Python vocabulary -------------------------------

struct Res {
    verdict: &'static str,
    /// The Python reasons this Rust outcome is equal to (several when Rust folds codes together).
    reasons: Vec<&'static str>,
    receipt: bool,
    state: Option<&'static str>,
    fork: bool,
    id: Option<MessageId>,
    events: Vec<Value>,
}

fn record_status(record: &Record) -> &'static str {
    match (record.kind, record.retracted.is_some(), record.hidden) {
        (Kind::Message, false, _) => "visible",
        (Kind::Message, true, _) | (Kind::Stub, true, false) => "retracted",
        (Kind::Stub, _, true) => "hidden",
        (Kind::Stub, false, false) => "forgotten",
        (Kind::Retract, _, _) => "retract",
        (Kind::PendingRetract, _, _) => "retract_pending",
    }
}

// ---- one scenario ----------------------------------------------------------------------------------

struct Run<'a> {
    name: String,
    ids: &'a Ids,
    group: NodeId,
    gid: [u8; 32],
    owner: Identity,
    log: Group,
    mem_wires: Vec<Vec<u8>>,
    senders: Vec<NodeId>,
    fed: usize,
    blocked: BTreeSet<NodeId>,
    store: MessageStore,
    dir: Dir,
    named: BTreeMap<String, Vec<u8>>,
    /// A state-changing step Rust does not model ran: later steps are no longer comparable.
    stopped: bool,
    report: &'a mut Report,
}

impl<'a> Run<'a> {
    fn diff(&mut self, step: Option<usize>, field: impl Into<String>, python: Value, rust: Value) {
        if python != rust {
            self.report.diffs.push(Diff {
                scenario: self.name.clone(),
                step,
                field: field.into(),
                python,
                rust,
            });
        }
    }

    fn note(&mut self, step: Option<usize>, text: impl Into<String>) {
        self.report
            .notes
            .push((self.name.clone(), step, text.into()));
    }

    /// Compare `python[key]` with `rust`. A key Python does not report is not compared.
    fn field(&mut self, step: usize, python: &Value, key: &str, rust: Value) {
        if let Some(expected) = python.get(key) {
            let expected = expected.clone();
            self.diff(Some(step), key, expected, rust);
        }
    }

    fn feed_membership(&mut self, wires: &[Vec<u8>]) {
        for wire in wires {
            let sender = self.senders[self.fed % self.senders.len()];
            self.fed += 1;
            let batch = serde_json::to_vec(&GroupEvents {
                group_id: self.group,
                events: vec![URL_SAFE_NO_PAD.encode(wire)],
            })
            .unwrap();
            self.log
                .intake(self.group, sender, now0(), &batch)
                .expect("membership intake");
            self.mem_wires.push(wire.clone());
        }
    }

    fn with_env<R>(&mut self, work: impl FnOnce(&mut MessageStore, &mut Env, &Path) -> R) -> R {
        let mut membership = Membership::new(self.group, &self.log);
        let blocked = self.blocked.clone();
        let blocked = move |author: &NodeId| blocked.contains(author);
        let mut env = Env {
            identity: &self.owner,
            membership: &mut membership,
            clock: Clock::default(),
            blocked: &blocked,
            catchup: false,
            witness_members: None,
        };
        let path = self.dir.0.join("store.json");
        work(&mut self.store, &mut env, &path)
    }

    // ---- membership block ------------------------------------------------------------------------

    fn compare_membership(&mut self, expected: &Value) {
        let state = &self.log.resolution;
        let members: Vec<String> = state.members.keys().map(|node| node.to_string()).collect();
        let admins: Vec<String> = state
            .members
            .iter()
            .filter(|(_, member)| member.role == Role::Admin)
            .map(|(node, _)| node.to_string())
            .collect();
        let (e_members, e_admins) = (
            expected["final_members"].clone(),
            expected["final_admins"].clone(),
        );
        self.diff(None, "membership.final_members", e_members, json!(members));
        self.diff(None, "membership.final_admins", e_admins, json!(admins));
        let mut rows = Vec::new();
        for row in expected["events"].as_array().unwrap() {
            let Some(id) = row["id"].as_str() else {
                continue;
            };
            let id: EventId = hex::decode(id).unwrap().try_into().unwrap();
            let state = &self.log.resolution;
            let actual = match row["verdict"].as_str().unwrap() {
                "accepted" => json!(state.accepted.contains(&id)),
                "buffered" => json!(self.log.waiting.iter().any(|copy| copy.event.id() == id)),
                "duplicate" => json!(self.log.held.contains_key(&id)),
                "invalid" | "rejected" => match row["reason"].as_str().unwrap() {
                    "bad_signature" => json!(true),
                    why => json!(
                        state.rejected.get(&id).map(super::super::reports::reason) == Some(why)
                    ),
                },
                other => panic!("unexpected membership verdict {other}"),
            };
            rows.push((row["index"].clone(), actual));
        }
        for (index, actual) in rows {
            self.diff(
                None,
                format!("membership.event[{index}]"),
                json!(true),
                actual,
            );
        }
    }

    // ---- build / decode ----------------------------------------------------------------------------

    fn compare_fields(&mut self, step: usize, exp: &Value, decoded: &Decoded, skip: &[&str]) {
        for (key, value) in decoded.fields() {
            if skip.contains(&key) {
                continue;
            }
            self.field(step, exp, key, value);
        }
        // Everything Python reports about the item must exist on the Rust side too.
        let reported = [
            "kind",
            "group_id",
            "author",
            "seq",
            "seen",
            "log_tips",
            "M",
            "signature",
            "msg_id",
            "fp",
            "wire_len",
            "text_commit",
            "stub",
            "salt",
            "text_len",
            "text_hex",
            "target_msg_id",
        ];
        let rust: BTreeSet<&str> = decoded.fields().keys().copied().collect();
        for key in reported {
            if exp.get(key).is_some() && !rust.contains(key) && !skip.contains(&key) {
                self.diff(
                    Some(step),
                    format!("{key} (reported by Python only)"),
                    exp[key].clone(),
                    Value::Null,
                );
            }
        }
    }

    fn build(&mut self, step: usize, inp: &Value, exp: &Value) {
        let signer = self.ids.by_label(inp["signer"].as_str().unwrap());
        let seen: Vec<MessageFingerprint> = inp["seen"]
            .as_array()
            .unwrap()
            .iter()
            .map(|fp| unhex(fp).try_into().unwrap())
            .collect();
        let tips: Vec<LogTip> = inp["log_tips"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tip| unhex(tip).try_into().unwrap())
            .collect();
        let seq = inp["seq"].as_u64().unwrap();
        let (decoded, wire) = if inp["kind"] == "message" {
            let salt: [u8; 16] = unhex(&inp["salt"]).try_into().unwrap();
            let text = String::from_utf8(unhex(&inp["text_hex"])).unwrap();
            let message =
                GroupMessage::sign(&signer, self.gid, seq, &seen, &tips, salt, &text).unwrap();
            let wire = message.wire().to_vec();
            (Decoded::Message(message), wire)
        } else {
            let target: MessageId = unhex32(&inp["target"]);
            let retract = Retract::sign(&signer, self.gid, seq, &seen, &tips, target).unwrap();
            let wire = retract.wire().to_vec();
            (Decoded::Retract(retract), wire)
        };
        self.compare_fields(step, exp, &decoded, &[]);
        self.field(step, exp, "wire", hx(&wire));
        let key = signer.public_key();
        self.field(
            step,
            exp,
            "signature_valid",
            json!(decoded.signed().verify(&key)),
        );
        self.named
            .insert(inp["name"].as_str().unwrap().to_owned(), wire);
    }

    fn wire_of(&self, inp: &Value, key: &str, reference: &str) -> Vec<u8> {
        match inp.get(key) {
            Some(hexed) => unhex(hexed),
            None => self.named[inp[reference].as_str().unwrap()].clone(),
        }
    }

    fn decode(&mut self, step: usize, inp: &Value, exp: &Value) {
        let wire = self.wire_of(inp, "wire", "ref");
        let expected_group: [u8; 32] = match inp.get("expected_group").filter(|v| !v.is_null()) {
            Some(group) => unhex32(group),
            // Python checks the group only when one is expected: use the item's own.
            None => wire
                .get(2..34)
                .map_or([0; 32], |bytes| bytes.try_into().unwrap()),
        };
        let stub_form = inp["form"] == "stub";
        let result = if stub_form {
            Stub::decode(&wire, expected_group).map(Decoded::Stub)
        } else {
            Item::decode(&wire, expected_group).map(|item| match item {
                Item::Message(message) => Decoded::Message(message),
                Item::Retract(retract) => Decoded::Retract(retract),
            })
        };
        match result {
            Err(error) => {
                self.diff(
                    Some(step),
                    "verdict",
                    exp["verdict"].clone(),
                    json!("malformed"),
                );
                self.reason_field(step, &exp["reason"], error);
            }
            Ok(decoded) => {
                self.diff(
                    Some(step),
                    "verdict",
                    exp["verdict"].clone(),
                    json!("decoded"),
                );
                self.compare_fields(step, exp, &decoded, &[]);
                if let Some(public) = inp.get("public_identity") {
                    let bytes: [u8; 64] = unhex(public).try_into().unwrap();
                    let valid = PublicKey::from_bytes(&bytes).is_ok_and(|key| {
                        key.node_id() == decoded.signed().author() && decoded.signed().verify(&key)
                    });
                    self.field(step, exp, "signature_valid", json!(valid));
                }
            }
        }
    }

    /// Compare a Python malformed reason with the `MessageError` that Rust returned.
    fn reason_field(&mut self, step: usize, python: &Value, error: MessageError) {
        let codes = python_codes(error);
        let reason = python.as_str().unwrap_or("");
        if codes.contains(&reason) {
            if codes.len() > 1 {
                self.note(
                    Some(step),
                    format!("Rust {error:?} stands for Python {codes:?}; Python says {reason}"),
                );
            }
        } else {
            self.diff(
                Some(step),
                "reason",
                python.clone(),
                json!(format!("{error:?} ({codes:?})")),
            );
        }
    }

    // ---- receive ---------------------------------------------------------------------------------------

    /// The Python verdict vocabulary for what the store did with one item.
    fn describe(
        &self,
        outcome: &Intake,
        before: &Before,
        stub_path: bool,
        wire_item: Option<&Decoded>,
    ) -> Res {
        let mut res = Res {
            verdict: "accepted",
            reasons: vec![],
            receipt: outcome.receipt_allowed(),
            state: None,
            fork: false,
            id: None,
            events: vec![],
        };
        match outcome {
            Intake::Stored(stored) => {
                res.id = Some(stored.id);
                res.fork = stored.conflict.is_some();
                if let Some(conflict) = &stored.conflict {
                    res.events.push(json!({
                        "type": "conflict", "kind": "author_fork",
                        "author": conflict.author.to_string(), "seq": conflict.seq,
                        "msg_ids": conflict.ids.iter().map(hex::encode).collect::<Vec<_>>(),
                    }));
                }
                res.state = Some(match stored.kind {
                    StoredKind::Message => "visible",
                    StoredKind::Hidden => "hidden_stub",
                    StoredKind::RetractedOnArrival if stub_path => "retracted_stub_stored",
                    StoredKind::RetractedOnArrival => "retracted_on_arrival",
                    StoredKind::PendingRetract => "retract_pending",
                    StoredKind::Retract { marked: true, .. } => "retract_applied",
                    StoredKind::Retract { marked: false, .. } if before.target_held => {
                        "retract_recorded"
                    }
                    StoredKind::Retract { marked: false, .. } if before.early_exists => {
                        "retract_recorded"
                    }
                    StoredKind::Retract { marked: false, .. } => "retract_early",
                });
                if let StoredKind::Message = stored.kind
                    && let Some(item) = wire_item
                {
                    let header = item.signed().header();
                    res.events.push(json!({
                        "type": "group_msg_received", "msg_id": hex::encode(stored.id),
                        "author": header.author.to_string(), "seq": header.seq,
                    }));
                }
                if let StoredKind::Retract {
                    marked: true,
                    visible: true,
                } = stored.kind
                    && let Some(Decoded::Retract(retract)) = wire_item
                    && let Some(target) = self.store.records.get(&retract.target())
                    && let Some(mark) = target.retracted
                {
                    res.events.push(json!({
                        "type": "group_msg_retracted", "target_msg_id": hex::encode(retract.target()),
                        "by": mark.by.to_string(), "by_admin": mark.by_admin,
                    }));
                }
            }
            Intake::Duplicate { id } => {
                res.verdict = "duplicate";
                res.reasons = vec!["same_msg_id"];
                res.id = Some(*id);
                // Python names the way it applied a stored retract (`author`, `admin`, `early`);
                // Rust keeps only the effect on the target, so a duplicate retract has no state.
                res.state = self
                    .store
                    .records
                    .get(id)
                    .filter(|record| record.target.is_none())
                    .map(record_status);
            }
            Intake::Refused(refusal) => {
                res.verdict = "refused";
                match refusal {
                    Refusal::Malformed(error) => {
                        res.verdict = "malformed";
                        res.reasons = python_codes(*error).to_vec();
                    }
                    Refusal::NoView(ViewError::UnknownTip(_)) => {
                        res.verdict = "buffered";
                        res.reasons = vec!["unknown_log_tip"];
                    }
                    Refusal::NoView(ViewError::MissingAncestry(_)) => {
                        res.verdict = "buffered";
                        res.reasons = vec!["ancestry_incomplete"];
                    }
                    Refusal::NoView(ViewError::AmbiguousTip(_)) => {
                        res.verdict = "deferred";
                        res.reasons = vec!["ambiguous_log_tip"];
                    }
                    Refusal::NoView(ViewError::NoTips) => {
                        res.verdict = "buffered";
                        res.reasons = vec!["no_tips"];
                    }
                    Refusal::NotMember => {
                        res.verdict = "invalid";
                        res.reasons = vec!["author_unknown", "author_not_member"];
                    }
                    Refusal::BadSignature => {
                        res.verdict = "invalid";
                        res.reasons = vec!["bad_signature"];
                    }
                    Refusal::NotAuthorised => {
                        res.verdict = "invalid";
                        res.reasons = vec!["retract_not_authorized"];
                    }
                    Refusal::TargetNotMessage => {
                        res.verdict = "invalid";
                        res.reasons = vec!["retract_target_not_message"];
                    }
                    Refusal::Unavailable { author, seq } => {
                        res.reasons = vec!["unavailable_gap"];
                        if let Some(item) = wire_item {
                            res.events.push(json!({
                                "type": "group_msg_gap",
                                "missing_fps": [hex::encode(item.signed().fingerprint())],
                                "missing_seqs": [{"author": author.to_string(), "seq": seq}],
                                "why": "below_watermark",
                            }));
                        }
                    }
                    Refusal::TargetMismatch => {
                        res.verdict = "invalid";
                        res.reasons = vec!["target_mismatch"];
                    }
                    Refusal::NotEligible => {
                        res.verdict = "invalid";
                        res.reasons = vec!["not_eligible"];
                    }
                    Refusal::MissingWitness { .. } => {
                        res.reasons = vec!["missing_witness"];
                    }
                    Refusal::OwnAuthored => {
                        res.verdict = "invalid";
                        res.reasons = vec!["own_authored"];
                    }
                    Refusal::PendingRetractsFull => {
                        res.reasons = vec!["pending_retracts_full"];
                    }
                }
            }
            Intake::ForkIgnored { .. } => {
                res.verdict = "ignored";
                res.reasons = vec!["fork_limit"];
            }
        }
        res
    }

    fn compare_result(&mut self, step: usize, exp: &Value, res: &Res, held_id: Option<MessageId>) {
        self.diff(
            Some(step),
            "verdict",
            exp["verdict"].clone(),
            json!(res.verdict),
        );
        let python_reason = exp["reason"].as_str();
        match (python_reason, res.reasons.as_slice()) {
            (None, []) => {}
            (Some(reason), codes) if codes.contains(&reason) => {
                if codes.len() > 1 && res.verdict != "duplicate" {
                    self.note(
                        Some(step),
                        format!(
                            "Rust reports one outcome for Python {codes:?}; Python says {reason}"
                        ),
                    );
                }
            }
            (python, codes) => self.diff(
                Some(step),
                "reason",
                json!(python),
                json!(format!("{codes:?}")),
            ),
        }
        self.diff(
            Some(step),
            "receipt",
            exp["receipt"].clone(),
            json!(res.receipt),
        );
        if exp.get("state").is_some() {
            if res.verdict == "duplicate" && res.state.is_none() {
                self.note(
                    Some(step),
                    "duplicate of a stored retract: Python names how the retract was applied, Rust keeps only its effect",
                );
            } else {
                self.diff(Some(step), "state", exp["state"].clone(), json!(res.state));
            }
        }
        if let Some(fork) = exp.get("fork") {
            self.diff(Some(step), "fork", fork.clone(), json!(res.fork));
        }
        // The ID Python names: the Rust outcome knows it only when the item was taken in.
        if let (Some(python), Some(rust)) = (exp["msg_id"].as_str(), res.id) {
            self.diff(
                Some(step),
                "msg_id",
                json!(python),
                json!(hex::encode(rust)),
            );
        }
        if let Some(id) = exp["msg_id"].as_str() {
            let held = self.store.records.contains_key(&unhex32(&json!(id)));
            self.diff(Some(step), "held", exp["held"].clone(), json!(held));
        } else if let Some(id) = held_id {
            let held = self.store.records.contains_key(&id);
            self.diff(Some(step), "held", exp["held"].clone(), json!(held));
        }
        // Python's own events, without the one Rust does not report at all (a pending retract
        // dropped because its target was written by someone else).
        let mut python_events: Vec<Value> = exp["events"].as_array().unwrap().clone();
        let discarded = python_events
            .iter()
            .filter(|event| event["type"] == "pending_retract_discarded")
            .count();
        python_events.retain(|event| event["type"] != "pending_retract_discarded");
        if discarded > 0 {
            self.diff(
                Some(step),
                "events.pending_retract_discarded",
                json!(discarded),
                json!(0),
            );
        }
        let mut rust_events = res.events.clone();
        python_events.sort_by_key(Value::to_string);
        rust_events.sort_by_key(Value::to_string);
        self.diff(
            Some(step),
            "events",
            Value::Array(python_events),
            Value::Array(rust_events),
        );
    }

    fn before(&self, target: Option<MessageId>) -> Before {
        let target_held = target.is_some_and(|id| self.store.records.contains_key(&id));
        let early_exists = target.is_some_and(|id| {
            self.store
                .records
                .values()
                .any(|record| record.kind == Kind::Retract && record.target == Some(id))
        });
        Before {
            target_held,
            early_exists,
        }
    }

    fn receive(&mut self, step: usize, inp: &Value, exp: &Value) {
        let wire = self.wire_of(inp, "wire", "ref");
        let decoded = Item::decode(&wire, self.gid).ok().map(|item| match item {
            Item::Message(message) => Decoded::Message(message),
            Item::Retract(retract) => Decoded::Retract(retract),
        });
        let target = match &decoded {
            Some(Decoded::Retract(retract)) => Some(retract.target()),
            _ => None,
        };
        let before = self.before(target);
        let outcome = self
            .with_env(|store, env, path| store.intake(path, env, &wire))
            .unwrap();
        let res = self.describe(&outcome, &before, false, decoded.as_ref());
        if let Some(item) = &decoded {
            let fields = item.fields();
            for key in ["kind", "author", "seq", "msg_id", "fp"] {
                self.field(step, exp, key, fields[key].clone());
            }
        } else {
            for key in ["kind", "author", "seq", "msg_id", "fp"] {
                self.field(step, exp, key, Value::Null);
            }
        }
        let held_id = decoded.as_ref().map(|item| item.signed().id());
        self.compare_result(step, exp, &res, held_id);
    }

    fn receive_stub(&mut self, step: usize, inp: &Value, exp: &Value) {
        let stub = self.wire_of(inp, "stub", "stub_ref");
        let retract = self.wire_of(inp, "retract", "retract_ref");
        let target = Retract::decode(&retract, self.gid)
            .ok()
            .map(|retract| retract.target());
        let before = self.before(target);
        let outcome = self
            .with_env(|store, env, path| store.intake_retracted_stub(path, env, &stub, &retract))
            .unwrap();
        // The events a Stored retract carries need the retract item to read the target.
        let retract_item = Retract::decode(&retract, self.gid)
            .ok()
            .map(Decoded::Retract);
        let res = self.describe(&outcome, &before, true, retract_item.as_ref());
        self.compare_result(step, exp, &res, None);
    }

    // ---- other ops ------------------------------------------------------------------------------------------

    fn evict(&mut self, step: usize, inp: &Value, exp: &Value) {
        let author = node_of(&inp["author"]);
        let through = inp["through_seq"].as_u64().unwrap();
        let doomed: Vec<MessageId> = self
            .store
            .records
            .values()
            .filter(|record| record.author() == author && record.signed.seq() <= through)
            .map(Record::id)
            .collect();
        for id in &doomed {
            self.store.evict(*id);
        }
        let mut removed: Vec<String> = doomed.iter().map(hex::encode).collect();
        removed.sort();
        self.field(step, exp, "removed", json!(removed));
        // Python sets the watermark to `through_seq` even when no record sat at that number; Rust
        // raises a watermark only to the number of a record it removes.
        let natural = self.store.floors.get(&author).copied().unwrap_or(0);
        self.field(step, exp, "watermark", json!(natural));
        let floor = self.store.floors.entry(author).or_insert(0);
        *floor = (*floor).max(through);
    }

    fn plan_send(&mut self, step: usize, inp: &Value, exp: &Value) {
        let author = node_of(&inp["author"]);
        let retract = inp["kind"] == "retract";
        let identity = self
            .ids
            .by_node(author)
            .expect("planning author is a transcript identity");
        if let Some(sign) = inp.get("sign").filter(|sign| !sign.is_null()) {
            assert_eq!(
                self.ids.by_label(sign["signer"].as_str().unwrap()).id(),
                author,
                "{}: a plan signed by someone other than the planning author",
                self.name
            );
        }
        let mut scratch = self.store.clone();
        scratch.owner = author;
        scratch.next_seq = inp["next_seq"].as_u64().unwrap();
        let path = self.dir.0.join("plan.json");
        let _ = std::fs::remove_file(&path);
        let (salt, text) = match inp.get("sign").filter(|sign| !sign.is_null()) {
            Some(sign) => (
                unhex(&sign["salt"]).try_into().unwrap(),
                String::from_utf8(unhex(&sign["text_hex"])).unwrap(),
            ),
            None => ([0_u8; 16], "x".to_owned()),
        };
        let target = inp.get("target").filter(|t| !t.is_null()).map(unhex32);
        let sent = {
            let mut membership = Membership::new(self.group, &self.log);
            let never = |_: &NodeId| false;
            let mut env = Env {
                identity: &identity,
                membership: &mut membership,
                clock: Clock::default(),
                blocked: &never,
                catchup: false,
                witness_members: None,
            };
            if retract {
                scratch.send_retract(&path, &mut env, target.expect("retract plan has a target"))
            } else {
                scratch.send_message(&path, &mut env, salt, &text)
            }
            .unwrap()
        };
        let python_verdict = exp["verdict"].as_str().unwrap();
        let (verdict, reasons): (&str, Vec<&str>) = match &sent {
            Sent::Saved(_) => ("ok", vec![]),
            Sent::Deferred(Deferral::NoHistory) => ("refused", vec!["no_membership_view"]),
            Sent::Deferred(Deferral::TooManyBranches(_)) => {
                ("deferred", vec!["too_many_open_branches"])
            }
            Sent::Deferred(Deferral::NoEquivalentTips) => ("deferred", vec!["no_equivalent_tips"]),
            Sent::Deferred(Deferral::AmbiguousPrefix(_)) => ("deferred", vec!["ambiguous_log_tip"]),
            Sent::Deferred(Deferral::Evidence(_) | Deferral::NotMember) => {
                ("refused", vec!["author_not_member_at_intended_view"])
            }
            Sent::Refused(Refusal::NotAuthorised) => (
                "refused",
                vec!["retract_target_unknown_non_admin", "retract_not_authorized"],
            ),
            Sent::Refused(other) => (
                "refused",
                vec![Box::leak(format!("{other:?}").into_boxed_str())],
            ),
        };
        self.diff(Some(step), "verdict", json!(python_verdict), json!(verdict));
        match (exp["reason"].as_str(), reasons.as_slice()) {
            (None, []) => {}
            (Some(reason), codes) if codes.contains(&reason) => {}
            (python, codes) => {
                self.diff(
                    Some(step),
                    "reason",
                    json!(python),
                    json!(format!("{codes:?}")),
                );
            }
        }
        if let Sent::Deferred(Deferral::TooManyBranches(count)) = &sent {
            self.field(step, exp, "open_branches", json!(count));
        }
        if let Sent::Saved(saved) = &sent {
            let header = Item::decode(&saved.wire, self.gid).unwrap();
            let header = header.signed().header();
            self.field(step, exp, "seq", json!(saved.seq));
            self.field(step, exp, "seen", hx_list(&header.seen));
            self.field(step, exp, "log_tips", hx_list(&header.log_tips));
            if inp.get("sign").is_some_and(|sign| !sign.is_null()) {
                self.field(step, exp, "wire", hx(&saved.wire));
                self.field(step, exp, "msg_id", hx(&saved.id));
                self.field(step, exp, "fp", hx(&saved.fingerprint));
                if let Some(name) = inp.get("name").and_then(Value::as_str) {
                    self.named.insert(name.to_owned(), saved.wire.clone());
                }
            }
        }
    }

    fn serve(&mut self, step: usize, inp: &Value, exp: &Value) {
        let requester = node_of(&inp["requester"]);
        let id = unhex32(&inp["msg_id"]);
        let mut result = "unavailable";
        let mut form = Value::Null;
        let mut wire = Value::Null;
        let mut retract_wire = Value::Null;
        let held = self.store.records.get(&id).map(|record| {
            (
                record.kind == Kind::Message || record.kind == Kind::Stub,
                record.signed.header().log_tips.clone(),
            )
        });
        if let Some((true, tips)) = held
            && self.log.resolution.members.contains_key(&requester)
        {
            let mut membership = Membership::new(self.group, &self.log);
            if let Ok(view) = membership.view(&tips)
                && view.members.contains_key(&requester)
                && let Some(served) = self.store.served(&self.owner, &id).unwrap()
            {
                result = "serve";
                match served {
                    Served::Message { wire: bytes } => {
                        form = json!("message");
                        wire = hx(&bytes);
                    }
                    Served::RetractedStub { stub, retract } => {
                        form = json!("retracted_stub");
                        wire = hx(&stub);
                        retract_wire = hx(&retract);
                    }
                }
            }
        }
        self.field(step, exp, "result", json!(result));
        self.field(step, exp, "form", form);
        self.field(step, exp, "wire", wire);
        self.field(step, exp, "retract_wire", retract_wire);
    }

    fn gap_report(&mut self, step: usize, inp: &Value, exp: &Value) {
        let mut by_fp: BTreeMap<MessageFingerprint, &Record> = BTreeMap::new();
        for record in self.store.records.values() {
            by_fp.insert(record.signed.fingerprint(), record);
        }
        let cited: BTreeSet<MessageFingerprint> = self
            .store
            .records
            .values()
            .flat_map(|record| record.signed.header().seen.iter().copied())
            .collect();
        let rust_cited: Vec<Value> = cited
            .iter()
            .map(|fp| {
                let state = match by_fp.get(fp) {
                    Some(record) => match record_status(record) {
                        "visible" => "held",
                        "retracted" => "retracted_stub",
                        "hidden" => "hidden_stub",
                        "forgotten" => "forgotten_stub",
                        _ => "held_retract",
                    },
                    None => "unresolved_gap",
                };
                json!({"fp": hex::encode(fp), "state": state})
            })
            .collect();
        self.field(step, exp, "cited", Value::Array(rust_cited));
        let mut authors: BTreeSet<NodeId> =
            self.store.records.values().map(Record::author).collect();
        authors.extend(self.store.floors.keys().copied());
        let mut rust_authors = serde_json::Map::new();
        let python_authors = exp["authors"].as_object().unwrap().clone();
        for author in authors {
            let mut held_seqs: Vec<u64> = self
                .store
                .records
                .values()
                .filter(|record| record.author() == author)
                .map(|record| record.signed.seq())
                .collect();
            held_seqs.sort_unstable();
            held_seqs.dedup();
            rust_authors.insert(
                author.to_string(),
                json!({
                    "watermark": self.store.floors.get(&author).copied().unwrap_or(0),
                    "held_seqs": held_seqs,
                }),
            );
        }
        let keys: BTreeSet<&String> = rust_authors.keys().chain(python_authors.keys()).collect();
        for author in keys {
            for field in ["watermark", "held_seqs"] {
                let python = python_authors
                    .get(author)
                    .map_or(Value::Null, |entry| entry[field].clone());
                let rust = rust_authors
                    .get(author)
                    .map_or(Value::Null, |entry| entry[field].clone());
                self.diff(Some(step), format!("authors.{field}"), python, rust);
            }
        }
        // The rest of the report (contiguity, reserved and reported gaps, the group_msg_gap
        // event) needs the catch-up retry budget and the gap states of GM-R11, which Rust step 2
        // does not have. Say so whenever Python reports something there.
        let _ = inp;
        let mut unmodelled = Vec::new();
        for (author, entry) in &python_authors {
            if !entry["gaps"].as_array().unwrap().is_empty() {
                unmodelled.push(format!("{author}: gaps"));
            }
            if !entry["reserved_unused"].as_array().unwrap().is_empty() {
                unmodelled.push(format!("{author}: reserved_unused"));
            }
        }
        if !exp["events"].as_array().unwrap().is_empty() {
            unmodelled.push("events".to_owned());
        }
        if !unmodelled.is_empty() {
            self.diff(
                Some(step),
                "gap states (not modelled)",
                json!(unmodelled),
                json!([]),
            );
        }
    }

    // ---- the final snapshot -----------------------------------------------------------------------------------

    fn final_snapshot(&mut self, expected: &Value) {
        let mut rust_records: BTreeMap<String, Value> = BTreeMap::new();
        for record in self.store.records.values() {
            let status = record_status(record);
            let served = self.store.served(&self.owner, &record.id()).unwrap();
            let serve_form = match &served {
                Some(Served::Message { .. }) => json!("message"),
                Some(Served::RetractedStub { .. }) => json!("retracted_stub"),
                None => Value::Null,
            };
            let serve_form = if record.target.is_some() {
                Value::Null
            } else {
                serve_form
            };
            let stored = if record.kind == Kind::Message {
                open_wire(&self.owner, self.group, record).unwrap().0
            } else {
                record.signed.bytes().to_vec()
            };
            let retracted = record.retracted;
            rust_records.insert(
                hex::encode(record.id()),
                json!({
                    "msg_id": hex::encode(record.id()),
                    "fp": hex::encode(record.signed.fingerprint()),
                    "kind": if record.target.is_some() { "retract" } else { "message" },
                    "author": record.author().to_string(),
                    "seq": record.signed.seq(),
                    "status": status,
                    "app_visible": status == "visible",
                    "has_text": record.kind == Kind::Message,
                    "stored_hex": hex::encode(stored),
                    "serve_form": serve_form,
                    "retracted_by": retracted.map(|mark| mark.by.to_string()),
                    "by_admin": retracted.map(|mark| mark.by_admin),
                    "retract_id": retracted.map(|mark| hex::encode(mark.id)),
                    "beyond_recall": record.kind == Kind::Message && retracted.is_some(),
                }),
            );
        }
        let python_records: BTreeMap<String, Value> = expected["records"]
            .as_array()
            .unwrap()
            .iter()
            .map(|record| {
                (
                    record["msg_id"].as_str().unwrap().to_owned(),
                    record.clone(),
                )
            })
            .collect();
        let keys: BTreeSet<&String> = rust_records.keys().chain(python_records.keys()).collect();
        for id in keys {
            let short = &id[..8];
            match (python_records.get(id), rust_records.get(id)) {
                (Some(python), Some(rust)) => {
                    // `authority` is the way Python's reference applied a retract; Rust keeps only
                    // the effect (the mark on the target).
                    for (key, value) in rust.as_object().unwrap() {
                        self.diff(
                            None,
                            format!("final.{key}"),
                            python[key].clone(),
                            value.clone(),
                        );
                        let _ = short;
                    }
                }
                (Some(python), None) => {
                    self.diff(
                        None,
                        "final.record",
                        python["status"].clone(),
                        json!("missing in Rust"),
                    );
                }
                (None, Some(rust)) => {
                    self.diff(
                        None,
                        "final.record",
                        json!("missing in Python"),
                        rust["status"].clone(),
                    );
                }
                (None, None) => {}
            }
        }
        // Pending retracts in arrival order.
        let mut pending: Vec<&Record> = self
            .store
            .records
            .values()
            .filter(|record| record.kind == Kind::PendingRetract)
            .collect();
        pending.sort_by_key(|record| record.arrival);
        let pending: Vec<String> = pending
            .iter()
            .map(|record| hex::encode(record.id()))
            .collect();
        self.diff(
            None,
            "final.pending_retracts",
            expected["pending_retracts"].clone(),
            json!(pending),
        );
        // Retracts held before their target: the first one per target.
        let mut early_records: Vec<&Record> = self
            .store
            .records
            .values()
            .filter(|record| record.kind == Kind::Retract)
            .filter(|record| {
                record
                    .target
                    .is_some_and(|target| !self.store.records.contains_key(&target))
            })
            .collect();
        early_records.sort_by_key(|record| record.arrival);
        let mut early = serde_json::Map::new();
        for record in early_records {
            early
                .entry(hex::encode(record.target.unwrap()))
                .or_insert(json!(hex::encode(record.id())));
        }
        self.diff(
            None,
            "final.early_retracts",
            expected["early_retracts"].clone(),
            Value::Object(early),
        );
        let watermarks: BTreeMap<String, u64> = self
            .store
            .floors
            .iter()
            .map(|(author, floor)| (author.to_string(), *floor))
            .collect();
        self.diff(
            None,
            "final.watermarks",
            expected["watermarks"].clone(),
            json!(watermarks),
        );
        let blocked: Vec<String> = self.blocked.iter().map(|node| node.to_string()).collect();
        self.diff(
            None,
            "final.blocked",
            expected["blocked"].clone(),
            json!(blocked),
        );
        let mut slots: BTreeMap<(NodeId, u64), Vec<String>> = BTreeMap::new();
        for record in self.store.records.values() {
            slots
                .entry((record.author(), record.signed.seq()))
                .or_default()
                .push(hex::encode(record.id()));
        }
        let forks: Vec<Value> = slots
            .into_iter()
            .filter(|(_, ids)| ids.len() > 1)
            .map(|((author, seq), mut ids)| {
                ids.sort();
                json!({"author": author.to_string(), "seq": seq, "msg_ids": ids})
            })
            .collect();
        self.diff(
            None,
            "final.forks",
            expected["forks"].clone(),
            Value::Array(forks),
        );
    }
}

struct Before {
    target_held: bool,
    early_exists: bool,
}

fn replay_scenario(ids: &Ids, scenario: &Value, expected: &Value, report: &mut Report) {
    let name = scenario["name"].as_str().unwrap().to_owned();
    assert_eq!(expected["name"], name.as_str());
    let group_hex = scenario["group_id"].as_str().unwrap();
    let group: NodeId = group_hex.parse().unwrap();
    let gid = *group.as_bytes();
    let owner = match scenario.get("receiver").and_then(Value::as_str) {
        Some(receiver) => ids
            .by_node(receiver.parse().unwrap())
            .expect("receiver is a transcript identity"),
        // Not a transcript identity: nothing in the scenario can be "the owner's own" item.
        None => identity_from([0xEE; 32]),
    };
    let dir = Dir::new();
    let path = dir.0.join("store.json");
    let store = MessageStore::open(&path, owner.id(), group, Limits::default()).unwrap();
    let blocked: BTreeSet<NodeId> = scenario
        .get("blocked")
        .and_then(Value::as_array)
        .map(|list| list.iter().map(node_of).collect())
        .unwrap_or_default();
    let mut run = Run {
        name: name.clone(),
        ids,
        group,
        gid,
        owner,
        log: Group::default(),
        mem_wires: Vec::new(),
        senders: (1..=5).map(|seed| identity_from([seed; 32]).id()).collect(),
        fed: 0,
        blocked,
        store,
        dir,
        named: BTreeMap::new(),
        stopped: false,
        report,
    };
    let wires: Vec<Vec<u8>> = scenario["membership"]
        .as_array()
        .unwrap()
        .iter()
        .map(unhex)
        .collect();
    run.feed_membership(&wires);
    run.compare_membership(&expected["membership"]);
    let steps = scenario["steps"].as_array().unwrap();
    let expected_steps = expected["steps"].as_array().unwrap();
    assert_eq!(steps.len(), expected_steps.len());
    for (step, (inp, exp)) in steps.iter().zip(expected_steps).enumerate() {
        let op = inp["op"].as_str().unwrap();
        if run.stopped {
            run.diff(
                Some(step),
                format!("not compared after an unmodelled step ({op})"),
                json!(true),
                json!(false),
            );
            continue;
        }
        run.report.steps += 1;
        match op {
            "build" => run.build(step, inp, exp),
            "decode" => run.decode(step, inp, exp),
            "receive" => run.receive(step, inp, exp),
            "receive_stub" => run.receive_stub(step, inp, exp),
            "evict" => run.evict(step, inp, exp),
            "plan_send" => run.plan_send(step, inp, exp),
            "serve" => run.serve(step, inp, exp),
            "gap_report" => run.gap_report(step, inp, exp),
            "set_blocked" => {
                run.blocked = inp["nodes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(node_of)
                    .collect();
            }
            "add_membership" => {
                let more: Vec<Vec<u8>> = inp["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(unhex)
                    .collect();
                run.feed_membership(&more);
                let members: Vec<String> = run
                    .log
                    .resolution
                    .members
                    .keys()
                    .map(|node| node.to_string())
                    .collect();
                run.field(step, exp, "final_members", json!(members));
            }
            "forget" => {
                // Rust step 2 has no per-message forget (known limit in the step 2 report).
                run.diff(
                    Some(step),
                    "op not modelled: forget",
                    json!(inp["msg_id"]),
                    json!(null),
                );
                run.stopped = true;
            }
            "prefix_match" => {
                // The prefix rule is a pure helper over raw IDs; Rust's `History::matching` takes
                // real events, and its unique/none/ambiguous cases are unit tests with
                // `with_prefix_len`. Nothing to replay.
                run.diff(
                    Some(step),
                    "op not modelled: prefix_match",
                    inp["prefix"].clone(),
                    json!(null),
                );
            }
            other => panic!("unknown transcript op {other}"),
        }
    }
    if !run.stopped {
        run.final_snapshot(&expected["final"]);
    } else {
        run.diff(
            None,
            "final snapshot not compared (unmodelled step ran)",
            json!(true),
            json!(false),
        );
    }
}

fn replay_all() -> Report {
    let input: Value = serde_json::from_str(INPUT).unwrap();
    let output: Value = serde_json::from_str(OUTPUT).unwrap();
    assert_eq!(input["format"], "pathweft-group-message-transcript-input/1");
    assert_eq!(
        output["format"],
        "pathweft-group-message-transcript-output/1"
    );
    let ids = Ids::load(&input);
    let scenarios = input["scenarios"].as_array().unwrap();
    let expected = output["scenarios"].as_array().unwrap();
    assert_eq!(scenarios.len(), 130);
    assert_eq!(scenarios.len(), expected.len());
    let mut report = Report::default();
    for (scenario, expected) in scenarios.iter().zip(expected) {
        replay_scenario(&ids, scenario, expected, &mut report);
        report.scenarios += 1;
    }
    report
}

fn is_known(diff: &Diff) -> Option<usize> {
    KNOWN.iter().position(|known| {
        known.scenario == diff.scenario
            && match known.at {
                At::Any => true,
                At::Step(step) => diff.step == Some(step),
                At::Final => diff.step.is_none(),
            }
            && match known.field.strip_suffix('*') {
                Some("") => true,
                Some(prefix) => diff.field.starts_with(prefix),
                None => diff.field == known.field,
            }
    })
}

#[test]
fn python_group_message_transcript_replays_in_rust() {
    let report = replay_all();
    if let Ok(path) = std::env::var("PATHWEFT_CROSSCHECK_REPORT") {
        let diffs: Vec<Value> = report
            .diffs
            .iter()
            .map(|diff| {
                json!({"scenario": diff.scenario, "step": diff.step, "field": diff.field,
                "python": diff.python, "rust": diff.rust,
                "known": is_known(diff).map(|index| json!({
                    "class": KNOWN[index].class.to_string(),
                    "key": KNOWN[index].key,
                    "why": KNOWN[index].why,
                }))})
            })
            .collect();
        let notes: Vec<Value> = report
            .notes
            .iter()
            .map(|(scenario, step, text)| json!({"scenario": scenario, "step": step, "note": text}))
            .collect();
        std::fs::write(
            path,
            serde_json::to_vec_pretty(
                &json!({"steps_compared": report.steps, "diffs": diffs, "notes": notes}),
            )
            .unwrap(),
        )
        .unwrap();
    }
    let mut used = vec![false; KNOWN.len()];
    let mut unexpected = Vec::new();
    for diff in &report.diffs {
        match is_known(diff) {
            Some(index) => used[index] = true,
            None => unexpected.push(format!(
                "{} step {:?} {}: python {} rust {}",
                diff.scenario, diff.step, diff.field, diff.python, diff.rust
            )),
        }
    }
    let stale: Vec<String> = KNOWN
        .iter()
        .zip(&used)
        .filter(|(_, used)| !**used)
        .map(|(known, _)| format!("{} {} ({})", known.scenario, known.field, known.key))
        .collect();
    assert!(
        unexpected.is_empty(),
        "{} unlisted differences:\n{}",
        unexpected.len(),
        unexpected.join("\n")
    );
    assert!(
        stale.is_empty(),
        "known differences that no longer occur:\n{}",
        stale.join("\n")
    );
    // The count of scenarios that match the Python reference with no difference at all, so a
    // scenario that starts differing (or stops) cannot slip through the table above unnoticed.
    let differing: BTreeSet<&str> = report
        .diffs
        .iter()
        .map(|diff| diff.scenario.as_str())
        .collect();
    let class_of = |class: char| -> BTreeSet<&str> {
        KNOWN
            .iter()
            .filter(|known| known.class == class)
            .map(|known| known.scenario)
            .collect()
    };
    assert_eq!(report.scenarios, 130);
    assert_eq!(
        report.scenarios - differing.len(),
        116,
        "scenarios that match exactly"
    );
    // The five class C readings were decided on 7 December (review fixes): C1 the Rust reading,
    // C2 to C5 the Python reading. No ambiguity is left in the table.
    assert!(class_of('C').is_empty(), "class C differences");
    assert_eq!(
        class_of('D').len(),
        14,
        "scenarios with a class D difference"
    );
    assert!(class_of('C').is_disjoint(&class_of('D')));
    assert_eq!(
        report.steps,
        380 - 4,
        "steps replayed (the rest come after an unmodelled step)"
    );
}
