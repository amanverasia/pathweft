//! Compare Rust and Python's canonical membership transcripts.
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::*;
use crate::group::EventError;

#[derive(Deserialize)]
struct Input {
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    group_id: String,
    events: Vec<String>,
    #[serde(default)]
    arrivals: Vec<Vec<usize>>,
}

fn fixture(file: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs")
        .join(format!("groups-membership-transcript-{file}.json"));
    std::fs::read(path).unwrap()
}

fn array<const N: usize>(hex: &str) -> [u8; N] {
    hex::decode(hex).unwrap().try_into().unwrap()
}

fn malformed(error: EventError) -> &'static str {
    match error {
        EventError::TooShort => "too_short",
        EventError::Oversized => "oversize",
        EventError::Version => "bad_version",
        EventError::Type => "bad_type",
        EventError::Length => "bad_length",
        EventError::TrailingBytes => "trailing_bytes",
        EventError::TooManyParents => "too_many_parents",
        EventError::CreateWithParents => "create_with_parents",
        EventError::NoParents => "no_parents",
        EventError::ParentOrder => "parents_unsorted",
        EventError::CreateGroupId => "create_group_id",
        EventError::CreateAuthor => "create_author_mismatch",
        EventError::Name => "bad_name",
        EventError::NameLength => "bad_name_length",
        EventError::Channel => "bad_channel",
        EventError::ChannelLength => "bad_channel_length",
        EventError::Label => "bad_label",
        EventError::LabelLength => "bad_label_length",
        EventError::Identity => "bad_identity",
        EventError::Signing => unreachable!("decoding does not sign"),
    }
}

fn reason(rejection: &Rejection) -> &'static str {
    match rejection {
        Rejection::WrongGroup => "wrong_group",
        Rejection::MissingParents(_) => "missing_ancestor",
        Rejection::ParentNotLocallyOk(_) => "parent_not_ok",
        Rejection::UnknownAuthor => "author_unknown",
        Rejection::BadSignature => "bad_signature",
        Rejection::EventCap => "log_full",
        Rejection::AuthorCap => "author_cap",
        Rejection::ReservedCapacity => "log_reserve",
        Rejection::AuthorNotMember => "author_not_member",
        Rejection::AuthorNotAdmin => "author_not_admin",
        Rejection::AlreadyMember => "add_already_member",
        Rejection::MemberCap => "members_full",
        Rejection::ReplacesCurrentMember | Rejection::ReplacesNeverMember => "replaces_invalid",
        Rejection::TargetNotMember => "target_not_member",
        Rejection::RemoveSelf => "remove_self",
        Rejection::TargetAlreadyAdmin => "target_already_admin",
        Rejection::TargetNotAdmin => "target_not_admin",
        Rejection::LastAdmin => "last_admin",
        Rejection::ParentRejected(_) => "parent_rejected",
        Rejection::Attacked(_) => "attacked",
        Rejection::Cycle => "undecided",
    }
}

/// Apply the transcript's intake boundary around the pure resolver. A bad signature
/// remains a diagnostic for the incoming copy, but its ID is absent from the held set.
fn resolve_held(group: GroupId, events: &mut Vec<Event>) -> (Resolution, BTreeSet<EventId>) {
    let result = resolve(group, events);
    let dropped: BTreeSet<_> = result
        .rejected
        .iter()
        .filter_map(|(&id, reason)| (*reason == Rejection::BadSignature).then_some(id))
        .collect();
    if dropped.is_empty() {
        return (result, dropped);
    }
    events.retain(|event| !dropped.contains(&event.id()));
    (resolve(group, events), dropped)
}

fn waiting_ids(events: &[Event], result: &Resolution) -> BTreeSet<EventId> {
    let mut waiting = BTreeSet::new();
    let mut children = BTreeMap::<EventId, Vec<EventId>>::new();
    for e in events {
        for parent in e.parents() {
            children.entry(*parent).or_default().push(e.id());
        }
    }
    let mut queue: VecDeque<_> = result
        .rejected
        .iter()
        .filter_map(|(&id, why)| matches!(why, Rejection::MissingParents(_)).then_some(id))
        .collect();
    while let Some(id) = queue.pop_front() {
        if waiting.insert(id)
            && let Some(children) = children.get(&id)
        {
            queue.extend(children);
        }
    }
    waiting
}

fn row(index: usize, id: Option<EventId>, verdict: &str, reason: Option<&str>) -> Value {
    json!({"index": index, "id": id.map(hex::encode), "verdict": verdict, "reason": reason})
}

fn event_rows(
    decoded: &[Result<Event, EventError>],
    result: &Resolution,
    waiting: &BTreeSet<EventId>,
    dropped: &BTreeSet<EventId>,
) -> Vec<Value> {
    let keys: BTreeMap<_, _> = decoded
        .iter()
        .flatten()
        .filter_map(|event| match event.body() {
            EventBody::Create {
                creator_identity, ..
            } => Some((event.author(), *creator_identity)),
            EventBody::Add { identity, .. } => Some((event.added_member().unwrap(), *identity)),
            _ => None,
        })
        .collect();
    let mut claimed = BTreeSet::new();
    decoded
        .iter()
        .enumerate()
        .map(|(index, event)| {
            let event = match event {
                Ok(event) => event,
                Err(error) => return row(index, None, "malformed", Some(malformed(*error))),
            };
            let id = event.id();
            let rejection = result.rejected.get(&id);
            let (verdict, why) = if claimed.contains(&id) {
                ("duplicate", Some("same_id"))
            } else if dropped.contains(&id) {
                ("invalid", Some("bad_signature"))
            } else if waiting.contains(&id) {
                ("buffered", Some("missing_ancestor"))
            } else {
                // Batch verdicts are keyed by signed message, but signature success
                // belongs to the copy even when authority later rejects the event.
                let key = keys.get(&event.author()).filter(|_| {
                    !matches!(
                        rejection,
                        Some(
                            Rejection::WrongGroup
                                | Rejection::UnknownAuthor
                                | Rejection::ParentNotLocallyOk(_)
                        )
                    )
                });
                if let Some(key) = key {
                    if !event.verify(key) {
                        return row(index, Some(id), "invalid", Some("bad_signature"));
                    }
                    claimed.insert(id);
                }
                if result.accepted.contains(&id) {
                    ("accepted", None)
                } else {
                    let verdict = if result.locally_ok.contains(&id) {
                        "rejected"
                    } else {
                        "invalid"
                    };
                    (
                        verdict,
                        Some(reason(rejection.expect("unaccepted event has a reason"))),
                    )
                }
            };
            row(index, Some(id), verdict, why)
        })
        .collect()
}

fn conflict_row(conflict: &Conflict) -> Value {
    let ids = |events: &[EventId]| events.iter().map(hex::encode).collect::<Vec<_>>();
    match conflict {
        Conflict::AuthorFork { member, events } => json!({
            "events": ids(events), "kind": "author_fork", "member": member.to_string()
        }),
        Conflict::MutualRemoval {
            members,
            events,
            senior,
        } => json!({
            "events": ids(events), "kind": "mutual_removal",
            "members": members.map(|member| member.to_string()), "senior": ids(senior)
        }),
        Conflict::Cycle { events } => {
            let mut events = ids(events);
            events.sort_unstable();
            json!({"events": events, "kind": "cycle"})
        }
        Conflict::LastAdminKept { event } => {
            json!({"events": [hex::encode(event)], "kind": "last_admin_kept"})
        }
        Conflict::MemberCap { event } => {
            json!({"events": [hex::encode(event)], "kind": "member_cap"})
        }
    }
}

fn role(role: Role) -> &'static str {
    match role {
        Role::Admin => "admin",
        Role::Member => "member",
    }
}

fn report_rows(
    events: &[Event],
    result: &Resolution,
    waiting: &BTreeSet<EventId>,
    dropped: &BTreeSet<EventId>,
) -> Value {
    let mut reports = json!({
        "member_added": [], "member_removed": [], "role_changed": [],
        "conflict": [], "rejected_event": [], "log_full": [], "log_gap": []
    });
    let mut push = |kind: &str, entry| reports[kind].as_array_mut().unwrap().push(entry);
    let mut conflicts = Vec::new();
    for report in &result.reports {
        match report {
            Report::Conflict(conflict) => conflicts.push(conflict_row(conflict)),
            Report::RejectedEvent { event, reason: why } if !waiting.contains(event) => {
                push(
                    "rejected_event",
                    json!({"event": hex::encode(event), "reason": reason(why)}),
                );
            }
            Report::LogFull { event } => {
                push(
                    "log_full",
                    json!({"event": hex::encode(event), "reason": reason(&result.rejected[event])}),
                );
            }
            Report::LogGap { missing } => {
                push(
                    "log_gap",
                    json!({"missing": missing.iter().map(hex::encode).collect::<Vec<_>>()}),
                );
            }
            _ => {}
        }
    }
    conflicts.sort_by(|a, b| {
        a["kind"].as_str().cmp(&b["kind"].as_str()).then_with(|| {
            let left = a["events"].as_array().unwrap();
            let right = b["events"].as_array().unwrap();
            left.iter()
                .map(Value::as_str)
                .cmp(right.iter().map(Value::as_str))
        })
    });
    for conflict in conflicts {
        push("conflict", conflict);
    }
    // Replay the same core effects with the current event in hand for Python's extra
    // provenance fields. Python includes the creator's implicit introduction.
    let by_id: BTreeMap<_, _> = events.iter().map(|event| (event.id(), event)).collect();
    let mut replay = Replay::default();
    let mut effects = Vec::new();
    for id in &result.canonical_order {
        let event = by_id[id];
        if matches!(event.body(), EventBody::Create { .. }) {
            push(
                "member_added",
                json!({"event": hex::encode(id), "member": event.author().to_string(), "introduced_by": event.author().to_string()}),
            );
        }
        replay.apply(event, |report| {
            match &report {
                Report::MemberAdded { member, introduced_by, event } => push(
                    "member_added", json!({"event": hex::encode(event), "member": member.to_string(), "introduced_by": introduced_by.to_string()})),
                Report::MemberRemoved { member, by, reason } => push(
                    "member_removed", json!({"event": hex::encode(id), "member": member.to_string(), "by": by.to_string(), "reason": match reason {
                        RemovalReason::Removed => "removed", RemovalReason::Left => "left", RemovalReason::Conflict => "conflict",
                    }})),
                Report::RoleChanged { member, from, to, by } => push(
                    "role_changed", json!({"event": hex::encode(id), "member": member.to_string(), "by": by.to_string(), "from": role(*from), "to": role(*to)})),
                _ => return,
            }
            effects.push(report);
        });
    }
    assert!(
        effects
            .iter()
            .eq(result.reports.iter().filter(|report| matches!(
                report,
                Report::MemberAdded { .. }
                    | Report::MemberRemoved { .. }
                    | Report::RoleChanged { .. }
            )))
    );
    let rejected = reports["rejected_event"].as_array_mut().unwrap();
    rejected.extend(
        dropped
            .iter()
            .map(|event| json!({"event": hex::encode(event), "reason": "bad_signature"})),
    );
    rejected.sort_by(|a, b| a["event"].as_str().cmp(&b["event"].as_str()));
    reports
}

fn arrival_row(state: &Resolution) -> Value {
    let mut accepted_hash = Sha256::new();
    for event in &state.accepted {
        accepted_hash.update(event);
    }
    let mut member_hash = Sha256::new();
    for (member, details) in &state.members {
        member_hash.update(member.0);
        member_hash.update([u8::from(details.role == Role::Admin)]);
    }
    json!({
        "acc_digest": hex::encode(accepted_hash.finalize()),
        "members_digest": hex::encode(member_hash.finalize()),
        "n_accepted": state.accepted.len()
    })
}

fn run(scenario: Scenario) -> Value {
    let group = array(&scenario.group_id);
    let decoded: Vec<_> = scenario
        .events
        .iter()
        .map(|wire| Event::decode(&hex::decode(wire).unwrap()))
        .collect();
    let mut events: Vec<_> = decoded
        .iter()
        .filter_map(|e| e.as_ref().ok())
        .cloned()
        .collect();
    let (result, dropped) = resolve_held(group, &mut events);
    let waiting = waiting_ids(&events, &result);
    // The node has a separate packet-by-packet replay of these fixtures.
    let arrivals: Vec<_> = scenario
        .arrivals
        .iter()
        .map(|order| {
            let mut events: Vec<_> = order
                .iter()
                .filter_map(|&index| decoded[index].as_ref().ok())
                .cloned()
                .collect();
            let (state, arrival_dropped) = resolve_held(group, &mut events);
            assert_eq!(
                arrival_dropped, dropped,
                "batch permutation changed dropped IDs in {}",
                scenario.name
            );
            assert_eq!(
                state, result,
                "batch permutation changed resolution in {}",
                scenario.name
            );
            arrival_row(&state)
        })
        .collect();
    json!({
        "name": scenario.name,
        "group_id": scenario.group_id,
        "events": event_rows(&decoded, &result, &waiting, &dropped),
        "canonical_order": result.canonical_order.iter().map(hex::encode).collect::<Vec<_>>(),
        "members": result.members.keys().map(ToString::to_string).collect::<Vec<_>>(),
        "admins": result.admins.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "reports": report_rows(&events, &result, &waiting, &dropped),
        "arrivals": arrivals,
    })
}

#[test]
fn python_transcript_matches_bytes() {
    let input: Input = serde_json::from_slice(&fixture("input")).unwrap();
    let scenarios: Vec<_> = input.scenarios.into_iter().map(run).collect();
    let actual = json!({
        "format": "pathweft-group-membership-transcript-output/1",
        "scenarios": scenarios,
    });
    let mut bytes = serde_json::to_vec(&actual).unwrap();
    bytes.push(b'\n');
    if let Some(path) = std::env::var_os("PATHWEFT_GROUP_TRANSCRIPT_OUTPUT") {
        std::fs::write(path, &bytes).unwrap();
    }

    let expected = fixture("output");
    if bytes != expected {
        let expected: Value = serde_json::from_slice(&expected).unwrap();
        let expected = expected["scenarios"].as_array().unwrap();
        assert_eq!(scenarios.len(), expected.len());
        let differences: Vec<_> = scenarios
            .iter()
            .zip(expected)
            .filter(|(rust, python)| rust != python)
            .map(|(rust, python)| {
                let fields: Vec<_> = rust
                    .as_object()
                    .unwrap()
                    .keys()
                    .filter(|key| rust[*key] != python[*key])
                    .collect();
                (rust["name"].as_str().unwrap(), fields)
            })
            .collect();
        panic!("canonical Rust transcript bytes differ from the Python fixture: {differences:?}");
    }
}

#[test]
fn bad_copy_cannot_claim_id_of_authority_rejected_event() {
    let signer = crate::Identity::from_seed([17; 32]).unwrap();
    let key = signer.public_key();
    let root = Event::sign(
        &signer,
        [0; 32],
        &[],
        EventBody::Create {
            name: "Group".into(),
            channel: "test.group".parse().unwrap(),
            creator_identity: key,
            nonce: [0; 16],
        },
    )
    .unwrap();
    let event = Event::sign(
        &signer,
        root.id(),
        &[root.id()],
        EventBody::Add {
            identity: key,
            replaces: None,
            label: String::new(),
        },
    )
    .unwrap();
    let mut wire = event.wire().to_vec();
    *wire.last_mut().unwrap() ^= 1;
    let bad = Event::decode(&wire).unwrap();
    let id = event.id();
    let result = resolve(root.id(), &[root.clone(), bad.clone(), event.clone()]);
    let rows = event_rows(
        &[Ok(root), Ok(bad), Ok(event)],
        &result,
        &BTreeSet::new(),
        &BTreeSet::new(),
    );
    assert_eq!(rows[1], row(1, Some(id), "invalid", Some("bad_signature")));
    assert_eq!(
        rows[2],
        row(2, Some(id), "invalid", Some("add_already_member"))
    );
}

#[test]
fn grouped_conflicts_project_to_d20_json() {
    let a = NodeId([1; 32]);
    let b = NodeId([2; 32]);
    let first = [3; 32];
    let second = [4; 32];
    let ids = [hex::encode(first), hex::encode(second)];
    assert_eq!(
        conflict_row(&Conflict::AuthorFork {
            member: a,
            events: vec![first, second]
        }),
        json!({"events": ids, "kind": "author_fork", "member": a.to_string()})
    );
    assert_eq!(
        conflict_row(&Conflict::MutualRemoval {
            members: [a, b],
            events: vec![first, second],
            senior: vec![second],
        }),
        json!({
            "events": ids, "kind": "mutual_removal",
            "members": [a.to_string(), b.to_string()], "senior": [hex::encode(second)]
        })
    );
}

#[test]
fn group_resolver_cache_matches_plain_resolution() {
    let input: Input = serde_json::from_slice(&fixture("input")).unwrap();
    for scenario in input.scenarios {
        let group = array(&scenario.group_id);
        let decoded: Vec<_> = scenario
            .events
            .iter()
            .map(|wire| Event::decode(&hex::decode(wire).unwrap()).ok())
            .collect();
        let original: Vec<_> = (0..decoded.len()).collect();
        for order in std::iter::once(&original).chain(&scenario.arrivals) {
            let events: Vec<_> = order.iter().filter_map(|&i| decoded[i].clone()).collect();
            let mut cached = Resolver::default();
            for end in [events.len() / 3, events.len() * 2 / 3, events.len()] {
                let prefix = &events[..end];
                assert_eq!(
                    cached.resolve(group, prefix),
                    resolve(group, prefix),
                    "{} with {end} event copies",
                    scenario.name
                );
            }
        }
    }
}

/// Leaving out the held events that are not locally valid never changes members, admins or the
/// accepted set, in every fixture scenario (E-7 step 2 review, fix 1). Leaving out the rejected
/// ones can, and one fixture shows it.
#[test]
fn leaving_out_events_that_are_not_locally_ok_changes_nothing_in_the_fixtures() {
    let input: Input = serde_json::from_slice(&fixture("input")).unwrap();
    let (mut checked, mut accepted_only_differs) = (0, Vec::new());
    for scenario in input.scenarios {
        let group = array(&scenario.group_id);
        let events: Vec<_> = scenario
            .events
            .iter()
            .filter_map(|wire| Event::decode(&hex::decode(wire).unwrap()).ok())
            .collect();
        let full = resolve(group, &events);
        let part = |keep: &BTreeSet<EventId>| {
            let kept: Vec<_> = events
                .iter()
                .filter(|event| keep.contains(&event.id()))
                .cloned()
                .collect();
            resolve(group, &kept)
        };
        let ok = part(&full.locally_ok);
        assert!(
            ok.members == full.members && ok.admins == full.admins && ok.accepted == full.accepted,
            "{}",
            scenario.name
        );
        let accepted = part(&full.accepted);
        if accepted.members != full.members || accepted.admins != full.admins {
            accepted_only_differs.push(scenario.name.clone());
        }
        checked += 1;
    }
    assert!(checked > 20);
    // The one fixture where a rejected senior shields an older event (finding S-29).
    assert_eq!(accepted_only_differs, ["finding-s29-seen-by-remover"]);
}

/// The tip selection on every membership fixture scenario: a cited set always resolves to the
/// full members and admins, and only the S-29 fixture needs a rejected event beside the accepted
/// open branches.
#[test]
fn the_tip_selection_gives_the_full_membership_in_every_fixture() {
    let input: Input = serde_json::from_slice(&fixture("input")).unwrap();
    let (mut selected, mut needing_more) = (0, Vec::new());
    for scenario in input.scenarios {
        let group = array(&scenario.group_id);
        let mut seen = BTreeSet::new();
        let events: Vec<_> = scenario
            .events
            .iter()
            .filter_map(|wire| Event::decode(&hex::decode(wire).unwrap()).ok())
            .filter(|event| seen.insert(event.id()))
            .collect();
        let full = resolve(group, &events);
        let history = crate::group::History::new(&events);
        match history.select_tips(group, &mut Resolver::default) {
            Ok(selection) => {
                let view = history
                    .view_at(group, &selection.tips, &mut Resolver::default())
                    .unwrap();
                assert!(
                    view.members == full.members && view.admins == full.admins,
                    "{}",
                    scenario.name
                );
                selected += 1;
                if !selection.added.is_empty() {
                    needing_more.push(scenario.name.clone());
                }
            }
            Err(error) => assert!(
                matches!(
                    error,
                    crate::group::TipsError::Empty
                        | crate::group::TipsError::TooManyBranches(_)
                        | crate::group::TipsError::AmbiguousPrefix(_)
                ),
                "{}: {error:?}",
                scenario.name
            ),
        }
    }
    assert!(selected > 20);
    assert_eq!(needing_more, ["finding-s29-seen-by-remover"]);
}
