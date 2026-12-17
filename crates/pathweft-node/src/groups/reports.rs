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

/// Whether every event that an `author_fork` row lists is an accepted `add` that replaces nobody.
/// (An accepted add can still do nothing when it found the group full or the person already in;
/// its own `member_cap` row then still shows.) `group show` gives this as `accepted_adds_only` on every row of
/// that fork (E-74, D-67). Only an admin may add, and an add is accepted only while its author's
/// admin rights hold, so such a fork is the concurrent adds of one admin. Several invitations
/// open at once in one group make exactly that, because each add cites the membership of the
/// moment it was offered. Adds unite, so the fork is harmless, and the app does not show it as a
/// conflict. An add that a concurrent removal or demotion of its author defeated is not accepted,
/// so that fork still shows. The report itself is unchanged (the spec's `author_fork`). A listed
/// event the log does not hold counts as no such add.
pub(super) fn accepted_adds_only(
    held: &BTreeMap<EventId, Held>,
    accepted: &BTreeSet<EventId>,
    events: &[Value],
) -> bool {
    !events.is_empty()
        && events.iter().all(|event| {
            event
                .as_str()
                .and_then(|id| hex::decode(id).ok())
                .and_then(|id| EventId::try_from(id).ok())
                .filter(|id| accepted.contains(id))
                .and_then(|id| held.get(&id))
                .is_some_and(|held| {
                    matches!(held.event.body(), EventBody::Add { replaces: None, .. })
                })
        })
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

#[cfg(test)]
mod tests {
    //! E-74, D-67: `group show` says which author forks are only accepted adds of new members (the
    //! forks that several invitations open at once make), so the app can leave them out of its
    //! conflicts. The reports themselves and every other row stay as they were.
    use super::*;

    fn identity(seed: u8) -> Identity {
        Identity::from_seed([seed; 32]).unwrap()
    }

    fn create(owner: &Identity) -> Event {
        Event::sign(
            owner,
            [0; 32],
            &[],
            EventBody::Create {
                name: "Forks".into(),
                channel: "example.team".parse().unwrap(),
                creator_identity: owner.public_key(),
                nonce: [1; 16],
            },
        )
        .unwrap()
    }

    /// An event of `author` in the group of `root` that cites `parents`.
    fn event(author: &Identity, root: &Event, parents: &[&Event], body: EventBody) -> Event {
        let mut parents: Vec<EventId> = parents.iter().map(|parent| parent.id()).collect();
        parents.sort_unstable();
        Event::sign(author, root.id(), &parents, body).unwrap()
    }

    fn add(author: &Identity, root: &Event, parents: &[&Event], member: &Identity) -> Event {
        let body = EventBody::Add {
            identity: member.public_key(),
            replaces: None,
            label: String::new(),
        };
        event(author, root, parents, body)
    }

    /// The conflict rows of `group show` on `owner`'s node after `events` arrived one by one.
    fn conflicts(owner: &Identity, events: &[&Event]) -> Vec<Value> {
        let group: NodeId = hex::encode(events[0].id()).parse().unwrap();
        let mut log = Group::default();
        for (index, event) in events.iter().enumerate() {
            let batch = GroupEvents {
                group_id: group,
                events: vec![URL_SAFE_NO_PAD.encode(event.wire())],
            };
            let now = Now {
                wall: None,
                start: Uuid::nil(),
                elapsed: index as u64,
            };
            log.intake(group, owner.id(), now, &serde_json::to_vec(&batch).unwrap())
                .unwrap();
        }
        let (decisions, contacts) = (Vec::new(), HashMap::new());
        let view = KeyView {
            owner: owner.id(),
            owner_key: owner.public_key(),
            decisions: &decisions,
            contacts: &contacts,
        };
        let rows = diagnostics(&log.resolution, &BTreeSet::new());
        let shown = show(group, owner.id(), &log, &rows, &view, None, 0).unwrap();
        finish_page(shown, "reports").unwrap()["reports"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["report"] == "conflict")
            .cloned()
            .collect()
    }

    fn forks(rows: &[Value]) -> Vec<&Value> {
        rows.iter()
            .filter(|row| row["kind"] == "author_fork")
            .collect()
    }

    fn ids(events: &[&Event]) -> BTreeSet<String> {
        events.iter().map(|event| hex::encode(event.id())).collect()
    }

    fn listed(rows: &[&Value]) -> BTreeSet<String> {
        rows.iter()
            .map(|row| row["event"].as_str().unwrap().to_owned())
            .collect()
    }

    /// Three invitations open at once: three adds by the admin that each cite the create. The
    /// resolver reports the spec's `author_fork`, one row per add, and each row says
    /// `accepted_adds_only`. A later change that cites all three joins the branches and leaves
    /// the fork as it was.
    #[test]
    fn group_show_marks_a_fork_of_accepted_adds_by_one_admin() {
        let [admin, b, c, d] = [1, 2, 3, 4].map(identity);
        let root = create(&admin);
        let [to_b, to_c, to_d] = [&b, &c, &d].map(|member| add(&admin, &root, &[&root], member));
        let rows = conflicts(&admin, &[&root, &to_b, &to_c, &to_d]);
        assert_eq!(rows.len(), 3, "{rows:?}");
        for row in &rows {
            assert_eq!(row["kind"], "author_fork");
            assert_eq!(row["member"], json!(admin.id()));
            assert_eq!(row["accepted"], true);
            assert_eq!(row["conflict_index"], 0);
            assert_eq!(row["accepted_adds_only"], true, "{row}");
        }
        assert_eq!(
            listed(&rows.iter().collect::<Vec<_>>()),
            ids(&[&to_b, &to_c, &to_d])
        );
        let promote = event(
            &admin,
            &root,
            &[&to_b, &to_c, &to_d],
            EventBody::Promote(c.id()),
        );
        assert_eq!(
            conflicts(&admin, &[&root, &to_b, &to_c, &to_d, &promote]),
            rows
        );
    }

    /// Every other author fork says `accepted_adds_only: false`, and every other kind of conflict
    /// has no such field: the app still shows them all.
    #[test]
    fn group_show_marks_every_other_fork_as_not_only_accepted_adds() {
        let [admin, b, c, d, b_new] = [1, 2, 3, 4, 5].map(identity);
        let root = create(&admin);
        let to_b = add(&admin, &root, &[&root], &b);
        let to_c_after_b = add(&admin, &root, &[&to_b], &c);
        let remove_b = event(&admin, &root, &[&to_b], EventBody::Remove(b.id()));
        let promote_b = event(&admin, &root, &[&to_b], EventBody::Promote(b.id()));

        // An add and a removal by one admin at the same time.
        let rows = conflicts(&admin, &[&root, &to_b, &to_c_after_b, &remove_b]);
        let mixed = forks(&rows);
        assert_eq!(listed(&mixed), ids(&[&to_c_after_b, &remove_b]));

        // An add and a role change by one admin at the same time.
        let rows = conflicts(&admin, &[&root, &to_b, &to_c_after_b, &promote_b]);
        let role_and_add = forks(&rows);
        assert_eq!(listed(&role_and_add), ids(&[&to_c_after_b, &promote_b]));

        // Two role changes by one admin at the same time.
        let promote_b_late = event(&admin, &root, &[&to_c_after_b], EventBody::Promote(b.id()));
        let promote_c = event(&admin, &root, &[&to_c_after_b], EventBody::Promote(c.id()));
        let rows = conflicts(
            &admin,
            &[&root, &to_b, &to_c_after_b, &promote_b_late, &promote_c],
        );
        let roles = forks(&rows);
        assert_eq!(listed(&roles), ids(&[&promote_b_late, &promote_c]));

        // A member who is no admin: two leaves at the same time fork; their adds are refused and
        // fork nothing.
        let leave = event(&b, &root, &[&to_b], EventBody::Leave);
        let leave_later = event(&b, &root, &[&to_c_after_b], EventBody::Leave);
        let rows = conflicts(&admin, &[&root, &to_b, &to_c_after_b, &leave, &leave_later]);
        let not_admin = forks(&rows);
        assert_eq!(listed(&not_admin), ids(&[&leave, &leave_later]));
        assert!(not_admin.iter().all(|row| row["member"] == json!(b.id())));
        let b_adds_c = add(&b, &root, &[&to_b], &c);
        let b_adds_d = add(&b, &root, &[&to_b], &d);
        assert!(conflicts(&admin, &[&root, &to_b, &b_adds_c, &b_adds_d]).is_empty());

        // Adds from the same membership that a concurrent removal of their author defeats: the
        // second admin removes the first while the first adds two people.
        let to_c_late = add(&admin, &root, &[&promote_b], &c);
        let to_d_late = add(&admin, &root, &[&promote_b], &d);
        let remove_admin = event(&b, &root, &[&promote_b], EventBody::Remove(admin.id()));
        let rows = conflicts(
            &admin,
            &[
                &root,
                &to_b,
                &promote_b,
                &to_c_late,
                &to_d_late,
                &remove_admin,
            ],
        );
        let defeated = forks(&rows);
        assert_eq!(listed(&defeated), ids(&[&to_c_late, &to_d_late]));
        assert!(defeated.iter().all(|row| row["accepted"] == false));

        // An add beside a replacement of a removed member's key: both are adds, one replaces.
        let replace_b = event(
            &admin,
            &root,
            &[&remove_b],
            EventBody::Add {
                identity: b_new.public_key(),
                replaces: Some(b.id()),
                label: String::new(),
            },
        );
        let to_c_after_removal = add(&admin, &root, &[&remove_b], &c);
        let rows = conflicts(
            &admin,
            &[&root, &to_b, &remove_b, &replace_b, &to_c_after_removal],
        );
        let replacement = forks(&rows);
        assert_eq!(
            listed(&replacement),
            ids(&[&replace_b, &to_c_after_removal])
        );
        assert!(replacement.iter().all(|row| row["accepted"] == true));

        // One report per author: a change made from the old membership joins a fork of adds, and
        // the whole fork shows.
        let to_c = add(&admin, &root, &[&root], &c);
        let rows = conflicts(&admin, &[&root, &to_b, &to_c, &promote_b]);
        let joined = forks(&rows);
        assert_eq!(listed(&joined), ids(&[&to_b, &to_c, &promote_b]));

        for (case, fork) in [
            ("an add and a removal", mixed),
            ("an add and a role change", role_and_add),
            ("two role changes", roles),
            ("not an admin", not_admin),
            ("defeated adds", defeated),
            ("a replacement", replacement),
            ("joined by a change", joined),
        ] {
            assert!(!fork.is_empty(), "{case}");
            for row in fork {
                assert_eq!(row["accepted_adds_only"], false, "{case}: {row}");
            }
        }

        // Both admins remove each other: a `mutual_removal`, with no such field.
        let remove_b_admin = event(&admin, &root, &[&promote_b], EventBody::Remove(b.id()));
        let rows = conflicts(
            &admin,
            &[&root, &to_b, &promote_b, &remove_b_admin, &remove_admin],
        );
        assert!(!rows.is_empty());
        for row in &rows {
            assert_eq!(row["kind"], "mutual_removal", "{row}");
            assert!(row.get("accepted_adds_only").is_none(), "{row}");
        }
    }
}
