use super::*;
use pathweft_core::group::{Conflict, EventError, Rejection, RemovalReason, Report, Role};

pub(super) fn malformed(error: EventError) -> &'static str {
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

pub(super) fn reason(rejection: &Rejection) -> &'static str {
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

pub(super) fn role(role: Role) -> &'static str {
    match role {
        Role::Admin => "admin",
        Role::Member => "member",
    }
}

pub(super) type Reports = BTreeMap<&'static str, Vec<Value>>;

pub(super) fn rows(resolution: &Resolution, missing: &BTreeSet<EventId>) -> Reports {
    let mut rows = diagnostics(resolution, missing);
    let mut push = |name, value| rows.entry(name).or_default().push(value);
    for (id, report) in &resolution.membership_effects {
        match report {
            Report::MemberAdded {
                member,
                introduced_by,
                ..
            } => push(
                "member_added",
                json!({"event":hex::encode(id),"member":member,"introduced_by":introduced_by}),
            ),
            Report::MemberRemoved { member, by, reason } => push(
                "member_removed",
                json!({"event":hex::encode(id),"member":member,"by":by,"reason":match reason {
                    RemovalReason::Removed => "removed",
                    RemovalReason::Left => "left",
                    RemovalReason::Conflict => "conflict",
                }}),
            ),
            Report::RoleChanged {
                member,
                from,
                to,
                by,
            } => push(
                "role_changed",
                json!({"event":hex::encode(id),"member":member,"from":role(*from),"to":role(*to),"by":by}),
            ),
            Report::KeyChangedPending { old, new, by } => push(
                "key_changed_pending",
                json!({"event":hex::encode(id),"member":new,"old":old,"new":new,"by":by}),
            ),
            _ => {}
        }
    }
    rows
}

pub(super) fn diagnostics(resolution: &Resolution, missing: &BTreeSet<EventId>) -> Reports {
    let mut rows = Reports::new();
    let mut push = |name, value| rows.entry(name).or_default().push(value);
    for report in &resolution.reports {
        match report {
            Report::Conflict(conflict) => push("conflict", conflict_row(conflict)),
            Report::RejectedEvent { event, reason: why } => push(
                "rejected_event",
                json!({"event": hex::encode(event), "reason": reason(why)}),
            ),
            Report::LogFull { event } => push(
                "log_full",
                json!({"event":hex::encode(event),"reason":reason(&resolution.rejected[event])}),
            ),
            _ => {}
        }
    }
    if !missing.is_empty() {
        push(
            "log_gap",
            json!({"missing":missing.iter().map(hex::encode).collect::<Vec<_>>()}),
        );
    }
    if let Some(conflicts) = rows.get_mut("conflict") {
        conflicts.sort_by(|a, b| {
            a["kind"].as_str().cmp(&b["kind"].as_str()).then_with(|| {
                a["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(Value::as_str)
                    .cmp(b["events"].as_array().unwrap().iter().map(Value::as_str))
            })
        });
    }
    rows
}

pub(super) fn changes(
    group: NodeId,
    before: &Resolution,
    after: &Resolution,
    previous: &Reports,
    current: &Reports,
    trigger: Option<NodeId>,
) -> Vec<(&'static str, Value)> {
    let effects = [
        "member_added",
        "member_removed",
        "role_changed",
        "key_changed_pending",
    ];
    let previous_rows: BTreeSet<_> = previous
        .iter()
        .flat_map(|(&kind, rows)| rows.iter().map(move |row| (kind, row.to_string())))
        .collect();
    let current_rows: BTreeSet<_> = current
        .iter()
        .flat_map(|(&kind, rows)| rows.iter().map(move |row| (kind, row.to_string())))
        .collect();
    let changed_members: BTreeSet<_> = effects
        .iter()
        .flat_map(|kind| {
            previous
                .get(kind)
                .into_iter()
                .flatten()
                .map(move |row| (*kind, row))
        })
        .filter(|(kind, row)| !current_rows.contains(&(*kind, row.to_string())))
        .filter_map(|(_, row)| row["member"].as_str())
        .collect();
    let mut reversed_events: BTreeSet<_> = before
        .accepted
        .difference(&after.accepted)
        .map(hex::encode)
        .collect();
    for id in before.accepted.difference(&after.accepted) {
        if let Some(Rejection::Attacked(attacker)) = after.rejected.get(id) {
            reversed_events.insert(hex::encode(attacker));
        }
    }
    let previously_held: BTreeSet<_> = before
        .accepted
        .iter()
        .chain(before.rejected.keys())
        .map(hex::encode)
        .collect();
    let mut changes = Vec::new();
    let mut push = |kind, mut row: Value, retroactive| {
        row["group"] = json!(group);
        if retroactive {
            row["retroactive"] = json!(true);
        }
        changes.push((kind, row));
    };
    for (&kind, rows) in current {
        for row in rows {
            if !previous_rows.contains(&(kind, row.to_string())) {
                let event = row["event"].as_str();
                let member = row["member"].as_str();
                let retroactive = (effects.contains(&kind)
                    && (member.is_some_and(|member| changed_members.contains(member))
                        || event.is_some_and(|id| {
                            previously_held.contains(id) || reversed_events.contains(id)
                        })))
                    || (kind == "rejected_event"
                        && event.is_some_and(|id| reversed_events.contains(id)));
                let mut row = row.clone();
                if retroactive && matches!(kind, "member_removed" | "role_changed") {
                    row["by"] = json!(trigger);
                }
                push(kind, row, retroactive);
            }
        }
    }
    // A newly rejected addition, removal or role grant may undo a visible change.
    // Report the reversal even when replay has no corresponding new effect.
    if !changed_members.is_empty() || !reversed_events.is_empty() {
        for (member, old) in &before.members {
            if let Some(new) = after.members.get(member) {
                if old.role != new.role
                    && !new_member_effect(previous, current, "role_changed", *member)
                {
                    push(
                        "role_changed",
                        json!({"member":member,"from":role(old.role),
                        "to":role(new.role),"by":trigger}),
                        true,
                    );
                }
            } else if !new_member_effect(previous, current, "member_removed", *member) {
                push(
                    "member_removed",
                    json!({"member":member,"by":trigger,
                    "reason":"conflict"}),
                    true,
                );
            }
        }
        for (member, new) in &after.members {
            if !before.members.contains_key(member)
                && !new_member_effect(previous, current, "member_added", *member)
            {
                push(
                    "member_added",
                    json!({"member":member,"introduced_by":new.introduced_by,
                    "event":hex::encode(new.event)}),
                    true,
                );
            }
        }
    }
    changes
}

fn new_member_effect(previous: &Reports, current: &Reports, kind: &str, member: NodeId) -> bool {
    current.get(kind).into_iter().flatten().any(|row| {
        row["member"] == json!(member) && !previous.get(kind).is_some_and(|rows| rows.contains(row))
    })
}
