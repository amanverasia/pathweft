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

pub(super) fn join(
    group: NodeId,
    proof: Vec<String>,
    add: EventId,
    signed_add: Event,
    owner: NodeId,
) -> Result<Group> {
    let mut log = Group::default();
    let events = proof
        .into_iter()
        .map(|wire| Ok(Event::decode(&hex::decode(wire)?)?))
        .collect::<Result<Vec<_>>>()?;
    for (index, event) in events
        .into_iter()
        .chain(std::iter::once(signed_add))
        .enumerate()
    {
        // The node verified this complete proof before saving consent in its private stage.
        log.held.insert(
            event.id(),
            Held {
                event,
                arrival: index as u64 + 1,
                signature_checked: true,
            },
        );
    }
    log.recompute(*group.as_bytes());
    ensure!(
        log.resolution
            .members
            .get(&owner)
            .is_some_and(|member| member.event == add),
        "consented add no longer resolves"
    );
    Ok(log)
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
