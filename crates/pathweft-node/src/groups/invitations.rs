//! Membership checks for an invitation. Candidate events stay outside the live log.
use super::*;
use pathweft_core::group::{MAX_EVENTS, preview_invitation_add};

fn exact_add(event: &Event, inviter: PublicKey, recipient: PublicKey) -> Result<()> {
    ensure!(
        event.author() == inviter.node_id()
            && matches!(event.body(), EventBody::Add { identity, replaces: None, .. } if *identity == recipient),
        "invitation does not contain the promised add"
    );
    Ok(())
}

fn check_resolution(
    resolution: &pathweft_core::group::Resolution,
    inviter: PublicKey,
    recipient: PublicKey,
    add: EventId,
) -> Result<()> {
    ensure!(
        resolution.admins.contains(&inviter.node_id())
            && resolution
                .members
                .get(&recipient.node_id())
                .is_some_and(|member| member.event == add),
        "the original add no longer admits the recipient; a new invitation is needed"
    );
    Ok(())
}

fn ancestry<'a>(
    add: EventId,
    parents: &[EventId],
    lookup: impl Fn(&EventId) -> Option<&'a Event>,
) -> Result<BTreeSet<EventId>> {
    let mut ids = BTreeSet::from([add]);
    let mut parents = parents.to_vec();
    while let Some(id) = parents.pop() {
        if ids.insert(id) {
            ensure!(ids.len() <= MAX_EVENTS, "invitation proof is too long");
            parents.extend(
                lookup(&id)
                    .context("invitation proof is missing a parent")?
                    .parents(),
            );
        }
    }
    Ok(ids)
}

pub(crate) fn verify_proof(
    group: NodeId,
    inviter: PublicKey,
    recipient: PublicKey,
    add: EventId,
    message: &[u8],
    proof: &[String],
) -> Result<Value> {
    let events = proof
        .iter()
        .map(|wire| Ok(Event::decode(&hex::decode(wire)?)?))
        .collect::<Result<Vec<_>>>()?;
    let mut seen = BTreeMap::new();
    for event in &events {
        ensure!(
            event.group_id() == *group.as_bytes()
                && event.parents().iter().all(|id| seen.contains_key(id))
                && seen.insert(event.id(), event).is_none(),
            "invitation events are out of order, repeated or for another group"
        );
    }
    ensure!(!seen.contains_key(&add), "proof contains the offered add");
    ensure!(events.len() < MAX_EVENTS, "invitation proof is too long");
    let (resolved, parents) =
        preview_invitation_add(*group.as_bytes(), &events, message, add, inviter, recipient)?;
    ensure!(
        ancestry(add, &parents, |id| seen.get(id).copied())?.len() == events.len() + 1,
        "invitation proof contains unrelated events"
    );
    ensure!(
        resolved.locally_ok.len() == events.len() + 1,
        "invalid invitation ancestry"
    );
    check_resolution(&resolved, inviter, recipient, add)?;
    let EventBody::Create { name, channel, .. } = seen
        .get(group.as_bytes())
        .context("missing signed creation")?
        .body()
    else {
        bail!("invitation proof has no signed group creation");
    };
    Ok(
        json!({"name":name, "channel":channel, "members":resolved.members.keys().collect::<Vec<_>>() }),
    )
}

pub(super) fn stage(
    group: NodeId,
    log: &Group,
    identity: &Identity,
    recipient: PublicKey,
    label: String,
) -> Result<Value> {
    ensure!(
        log.resolution.admins.contains(&identity.id()),
        "you are not a group admin"
    );
    ensure!(
        !log.resolution.members.contains_key(&recipient.node_id()),
        "recipient is already a member"
    );
    let add = Event::sign(
        identity,
        *group.as_bytes(),
        &log.resolution
            .next_parents(log.held.values().map(|entry| &entry.event)),
        EventBody::Add {
            identity: recipient,
            replaces: None,
            label,
        },
    )?;
    let ids = ancestry(add.id(), add.parents(), |id| {
        log.held.get(id).map(|held| &held.event)
    })?;
    let proof = export_order(log)
        .into_iter()
        .filter(|event| ids.contains(&event.id()))
        .map(|event| hex::encode(event.wire()))
        .collect::<Vec<_>>();
    verify_proof(
        group,
        identity.public_key(),
        recipient,
        add.id(),
        add.message(),
        &proof,
    )?;
    Ok(
        json!({"add":hex::encode(add.id()), "proposal":hex::encode(add.message()), "signed_add":hex::encode(add.wire()), "proof":proof}),
    )
}

/// Return the event if this is the first publication, or recover the original publication.
pub(super) fn publish(
    group: NodeId,
    log: &mut Group,
    inviter: PublicKey,
    recipient: PublicKey,
    wire: &str,
) -> Result<Option<Event>> {
    let add = Event::decode(&hex::decode(wire)?)?;
    exact_add(&add, inviter, recipient)?;
    ensure!(add.group_id() == *group.as_bytes(), "wrong group");
    ensure!(
        log.resolution.admins.contains(&inviter.node_id()),
        "you are no longer a group admin"
    );
    if log
        .held
        .get(&add.id())
        .is_some_and(|entry| entry.signature_checked)
    {
        check_resolution(&log.resolution, inviter, recipient, add.id())?;
        return Ok(None);
    }
    ensure!(
        !log.resolution.members.contains_key(&recipient.node_id()),
        "recipient is already a member"
    );
    let before: Vec<NodeId> = log.resolution.members.keys().copied().collect();
    log.append_local(*group.as_bytes(), &add)?;
    check_resolution(&log.resolution, inviter, recipient, add.id())?;
    // E-74: the adds of offers that were open together are concurrent, and the resolver applies
    // them in event-ID order. Near the member cap a later acceptance could take the last place
    // from someone who already joined, whose add would then do nothing; it is refused instead.
    ensure!(
        before
            .iter()
            .all(|member| log.resolution.members.contains_key(member)),
        "the add would push out a member; a new invitation is needed"
    );
    Ok(Some(add))
}

/// A separately verified proof may omit events this phone already knows.
/// Never let a preview write them, or trust a retained unchecked signature.
pub(super) fn retained_preview(
    group: NodeId,
    log: &Group,
    inviter: PublicKey,
    recipient: PublicKey,
    add: EventId,
    message: &[u8],
    proof: &[String],
) -> Result<Value> {
    let mut events = log
        .held
        .iter()
        .filter(|(id, _)| **id != add)
        .map(|(id, h)| (*id, h.event.clone()))
        .collect::<BTreeMap<_, _>>();
    for wire in proof {
        let event = Event::decode(&hex::decode(wire)?)?;
        events.insert(event.id(), event);
    }
    if events.len() + log.waiting.len() >= MAX_STORED {
        return Ok(json!({"reason":"group_store_full"}));
    }
    let events = events.into_values().collect::<Vec<_>>();
    let (resolved, _) =
        preview_invitation_add(*group.as_bytes(), &events, message, add, inviter, recipient)?;
    let owner = recipient.node_id();
    if log.resolution.members.contains_key(&owner)
        && resolved
            .members
            .get(&owner)
            .is_some_and(|member| member.event != add || log.held.contains_key(&add))
    {
        return Ok(json!({"reason":"already_member"}));
    }
    check_resolution(&resolved, inviter, recipient, add)?;
    let former = if log.resolution.members.contains_key(&owner) {
        // A missed removal is still only a proposal until confirmation.
        None
    } else if log.last_exit_removed().contains(&owner) {
        Some("removed")
    } else if log.resolution.membership_effects.iter().any(|(_, effect)| {
        matches!(effect,
        pathweft_core::group::Report::MemberRemoved { member, .. } if *member == owner)
    }) {
        Some("left")
    } else {
        None
    };
    Ok(json!({"former":former}))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Join {
    Joined,
    AlreadyMember,
    Stale,
    Full,
}

/// The caller owns a private working copy and saves it only on success.
pub(super) fn join(
    group: NodeId,
    log: &mut Group,
    proof: Vec<String>,
    add: EventId,
    signed_add: Event,
    owner: PublicKey,
) -> Result<Join> {
    ensure!(
        signed_add.id() == add
            && signed_add.group_id() == *group.as_bytes()
            && matches!(signed_add.body(), EventBody::Add {identity, replaces: None, ..} if *identity == owner),
        "wrong consented add"
    );
    let active = |log: &Group| {
        log.resolution
            .members
            .get(&owner.node_id())
            .filter(|member| member.identity == owner)
            .map(|member| member.event)
    };
    let before = active(log);
    if log
        .held
        .get(&add)
        .is_some_and(|held| held.signature_checked)
    {
        return Ok(match before {
            Some(id) if id == add => Join::Joined,
            Some(_) => Join::AlreadyMember,
            None => Join::Stale,
        });
    }
    let mut arrival = log.next_arrival()?;
    let events = proof
        .into_iter()
        .map(|wire| Ok(Event::decode(&hex::decode(wire)?)?))
        .collect::<Result<Vec<_>>>()?;
    for event in events.into_iter().chain(std::iter::once(signed_add)) {
        // Both the proof and confirmation were verified. Keep original arrivals,
        // including when repairing an unchecked copy with the same message ID.
        if let Some(held) = log.held.get_mut(&event.id()) {
            if !held.signature_checked {
                held.event = event;
                held.signature_checked = true;
            }
            continue;
        }
        if log.held.len() + log.waiting.len() >= MAX_STORED {
            return Ok(Join::Full);
        }
        log.held.insert(
            event.id(),
            Held {
                event,
                arrival,
                signature_checked: true,
            },
        );
        arrival = arrival
            .checked_add(1)
            .context("group arrival counter exhausted")?;
    }
    log.dirty = true;
    log.recompute(*group.as_bytes());
    Ok(match active(log) {
        Some(id) if id == add => Join::Joined,
        // A different return already reached disk. Never claim membership
        // based solely on an uncommitted candidate.
        Some(id) if Some(id) == before => Join::AlreadyMember,
        _ => Join::Stale,
    })
}

pub(super) enum Revocation {
    Closed,
    NeedsAdmin,
    Leave(Box<Event>),
}

pub(super) fn revoke(
    group: NodeId,
    log: &mut Group,
    recipient: PublicKey,
    add: EventId,
    leave: Option<String>,
) -> Result<Revocation> {
    if !log.resolution.accepted.contains(&add)
        || !log.resolution.members.contains_key(&recipient.node_id())
    {
        return Ok(Revocation::Closed);
    }
    ensure!(
        log.resolution.members[&recipient.node_id()].event == add,
        "invitation add is no longer current"
    );
    if log.resolution.admins.contains(&recipient.node_id()) && log.resolution.admins.len() == 1 {
        return Ok(Revocation::NeedsAdmin);
    }
    let leave = Event::decode(&hex::decode(
        leave.context("published invitation needs a signed leave")?,
    )?)?;
    ensure!(
        leave.group_id() == *group.as_bytes()
            && leave.author() == recipient.node_id()
            && leave.parents() == [add]
            && matches!(leave.body(), EventBody::Leave)
            && leave.verify(&recipient),
        "invalid invitation leave"
    );
    log.append_local(*group.as_bytes(), &leave)?;
    ensure!(
        !log.resolution.members.contains_key(&recipient.node_id()),
        "another admin must help the invited member leave"
    );
    Ok(Revocation::Leave(Box::new(leave)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invitation_proof_rejects_a_wrong_recipient_tampering_and_an_incomplete_history() {
        let inviter = Identity::generate().unwrap();
        let recipient = Identity::generate().unwrap();
        let other = Identity::generate().unwrap();
        let create = Event::sign(
            &inviter,
            [0; 32],
            &[],
            EventBody::Create {
                name: "Test group".into(),
                channel: "test.group".parse().unwrap(),
                creator_identity: inviter.public_key(),
                nonce: [1; 16],
            },
        )
        .unwrap();
        let group: NodeId = hex::encode(create.id()).parse().unwrap();
        let add = Event::sign(
            &inviter,
            create.id(),
            &[create.id()],
            EventBody::Add {
                identity: recipient.public_key(),
                replaces: None,
                label: String::new(),
            },
        )
        .unwrap();
        let proof = [hex::encode(create.wire())];
        let verify = |recipient, proof: &[String]| {
            verify_proof(
                group,
                inviter.public_key(),
                recipient,
                add.id(),
                add.message(),
                proof,
            )
        };
        assert!(verify(recipient.public_key(), &proof).is_ok());
        assert!(verify(other.public_key(), &proof).is_err());
        assert!(verify(recipient.public_key(), &[]).is_err());
        assert!(verify(recipient.public_key(), &proof[1..]).is_err());
        let mut wire = create.wire().to_vec();
        *wire.last_mut().unwrap() ^= 1;
        assert!(verify(recipient.public_key(), &[hex::encode(wire)]).is_err());
    }

    #[test]
    fn reinvite_merges_in_arrival_order_and_a_later_removal_defeats_the_held_add() {
        for leave in [true, false] {
            let admin = Identity::generate().unwrap();
            let owner = Identity::generate().unwrap();
            let create = Event::sign(
                &admin,
                [0; 32],
                &[],
                EventBody::Create {
                    name: "History".into(),
                    channel: "test.group".parse().unwrap(),
                    creator_identity: admin.public_key(),
                    nonce: [3; 16],
                },
            )
            .unwrap();
            let g = hex::encode(create.id()).parse().unwrap();
            let add = |parent: &Event| {
                Event::sign(
                    &admin,
                    create.id(),
                    &[parent.id()],
                    EventBody::Add {
                        identity: owner.public_key(),
                        replaces: None,
                        label: String::new(),
                    },
                )
                .unwrap()
            };
            let first = add(&create);
            let exit = if leave {
                Event::sign(&owner, create.id(), &[first.id()], EventBody::Leave)
            } else {
                Event::sign(
                    &admin,
                    create.id(),
                    &[first.id()],
                    EventBody::Remove(owner.id()),
                )
            }
            .unwrap();
            let again = add(&exit);
            let mut log = Group::default();
            for event in [&create, &first, &exit] {
                log.append_local(create.id(), event).unwrap();
            }
            let proof = vec![
                hex::encode(create.wire()),
                hex::encode(first.wire()),
                hex::encode(exit.wire()),
            ];
            let preview = retained_preview(
                g,
                &log,
                admin.public_key(),
                owner.public_key(),
                again.id(),
                again.message(),
                &proof,
            )
            .unwrap();
            assert_eq!(preview["former"], if leave { "left" } else { "removed" });
            assert!(
                retained_preview(
                    g,
                    &log,
                    admin.public_key(),
                    owner.public_key(),
                    first.id(),
                    first.message(),
                    &proof[..1]
                )
                .is_err()
            );
            assert!(
                join(
                    g,
                    &mut log,
                    proof.clone(),
                    again.id(),
                    again.clone(),
                    admin.public_key()
                )
                .is_err()
            );
            // Existing arrival numbers need not be consecutive.
            log.held.get_mut(&exit.id()).unwrap().arrival = 19;
            assert_eq!(
                join(
                    g,
                    &mut log,
                    proof.clone(),
                    again.id(),
                    again.clone(),
                    owner.public_key()
                )
                .unwrap(),
                Join::Joined
            );
            assert_eq!(log.held[&exit.id()].arrival, 19);
            assert_eq!(log.held[&again.id()].arrival, 20);
            let removal = Event::sign(
                &admin,
                create.id(),
                &[again.id()],
                EventBody::Remove(owner.id()),
            )
            .unwrap();
            log.append_local(create.id(), &removal).unwrap();
            assert_eq!(
                join(g, &mut log, proof, again.id(), again, owner.public_key()).unwrap(),
                Join::Stale
            );
        }
    }

    #[test]
    fn reinvite_full_store_is_distinct_from_conflict_and_stale() {
        let admin = Identity::generate().unwrap();
        let owner = Identity::generate().unwrap().public_key();
        let g = admin.id();
        let add = Event::sign(
            &admin,
            *g.as_bytes(),
            &[*g.as_bytes()],
            EventBody::Add {
                identity: owner,
                replaces: None,
                label: String::new(),
            },
        )
        .unwrap();
        // Only the size matters here. No resolver runs on the dummy slots.
        let mut log = Group::default();
        for n in 0..MAX_STORED {
            let mut id = [0; 32];
            id[..8].copy_from_slice(&(n as u64).to_be_bytes());
            log.held.insert(
                id,
                Held {
                    event: add.clone(),
                    arrival: n as u64,
                    signature_checked: true,
                },
            );
        }
        assert_eq!(
            retained_preview(
                g,
                &log,
                admin.public_key(),
                owner,
                add.id(),
                add.message(),
                &[]
            )
            .unwrap()["reason"],
            "group_store_full"
        );
        assert_eq!(
            join(g, &mut log, vec![], add.id(), add, owner).unwrap(),
            Join::Full
        );
    }

    #[test]
    fn invitation_publication_rejects_a_revoked_admin_and_a_superseded_add() {
        let inviter = Identity::generate().unwrap();
        let recipient = Identity::generate().unwrap();
        let other = Identity::generate().unwrap();
        let create = Event::sign(
            &inviter,
            [0; 32],
            &[],
            EventBody::Create {
                name: "Test group".into(),
                channel: "test.group".parse().unwrap(),
                creator_identity: inviter.public_key(),
                nonce: [1; 16],
            },
        )
        .unwrap();
        let group: NodeId = hex::encode(create.id()).parse().unwrap();
        let add = |who: PublicKey| EventBody::Add {
            identity: who,
            replaces: None,
            label: String::new(),
        };
        let offered = Event::sign(
            &inviter,
            create.id(),
            &[create.id()],
            add(recipient.public_key()),
        )
        .unwrap();
        let add_admin = Event::sign(
            &inviter,
            create.id(),
            &[create.id()],
            add(other.public_key()),
        )
        .unwrap();
        let promote = Event::sign(
            &inviter,
            create.id(),
            &[add_admin.id()],
            EventBody::Promote(other.id()),
        )
        .unwrap();
        let demote = Event::sign(
            &other,
            create.id(),
            &[promote.id()],
            EventBody::Demote(inviter.id()),
        )
        .unwrap();
        let mut log = Group::default();
        for event in [&create, &add_admin, &promote] {
            log.append_local(create.id(), event).unwrap();
        }
        // Both admins offer the same member. The other admin's add already
        // arrived by membership sync and wins over the late confirmation.
        let concurrent = |by: &Identity| {
            Event::sign(
                by,
                create.id(),
                &[promote.id()],
                add(recipient.public_key()),
            )
            .unwrap()
        };
        let mut pair = [concurrent(&inviter), concurrent(&other)];
        pair.sort_by_key(Event::id);
        let mut returned =
            Group::load(Some(log.file(recipient.id(), group)), recipient.id(), group).unwrap();
        returned.recompute(create.id());
        returned.append_local(create.id(), &pair[0]).unwrap();
        assert_eq!(
            join(
                group,
                &mut returned,
                vec![],
                pair[1].id(),
                pair[1].clone(),
                recipient.public_key()
            )
            .unwrap(),
            Join::AlreadyMember
        );
        assert_eq!(
            returned.resolution.members[&recipient.id()].event,
            pair[0].id()
        );
        let mut superseded =
            Group::load(Some(log.file(inviter.id(), group)), inviter.id(), group).unwrap();
        superseded.recompute(create.id());
        let different = Event::sign(
            &inviter,
            create.id(),
            &[promote.id()],
            add(recipient.public_key()),
        )
        .unwrap();
        superseded.append_local(create.id(), &different).unwrap();
        assert!(
            publish(
                group,
                &mut superseded,
                inviter.public_key(),
                recipient.public_key(),
                &hex::encode(offered.wire())
            )
            .is_err()
        );
        log.append_local(create.id(), &demote).unwrap();
        assert!(
            retained_preview(
                group,
                &log,
                inviter.public_key(),
                recipient.public_key(),
                offered.id(),
                offered.message(),
                &[hex::encode(create.wire())]
            )
            .is_err()
        );
        assert!(
            publish(
                group,
                &mut log,
                inviter.public_key(),
                recipient.public_key(),
                &hex::encode(offered.wire())
            )
            .is_err()
        );
    }
}
