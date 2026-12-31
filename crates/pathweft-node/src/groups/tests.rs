use super::*;
use pathweft_core::group::Role;
use sha2::{Digest, Sha256};

fn identity(seed: u8) -> Identity {
    Identity::from_seed([seed; 32]).unwrap()
}

fn id(bytes: EventId) -> NodeId {
    hex::encode(bytes).parse().unwrap()
}

fn now(elapsed: u64) -> Now {
    Now {
        wall: None,
        start: Uuid::nil(),
        elapsed,
    }
}

fn create(owner: &Identity) -> Event {
    Event::sign(
        owner,
        [0; 32],
        &[],
        EventBody::Create {
            name: "Test".into(),
            channel: "example.team".parse().unwrap(),
            creator_identity: owner.public_key(),
            nonce: [1; 16],
        },
    )
    .unwrap()
}

fn send(log: &mut Group, group: NodeId, sender: NodeId, now: Now, wire: &[u8]) -> Result<Intake> {
    log.intake(
        group,
        sender,
        now,
        &serde_json::to_vec(&GroupEvents {
            group_id: group,
            events: vec![URL_SAFE_NO_PAD.encode(wire)],
        })
        .unwrap(),
    )
}

fn missing(owner: &Identity, group: &Event, index: usize) -> Event {
    Event::sign(
        owner,
        group.id(),
        &[Sha256::digest(index.to_be_bytes()).into()],
        EventBody::Leave,
    )
    .unwrap()
}

#[test]
fn group_waiting_limits_and_age() {
    let owner = identity(1);
    let root = create(&owner);
    let group = id(root.id());
    let senders: Vec<_> = (2..=6).map(|seed| identity(seed).id()).collect();
    let mut log = Group::default();
    for index in 0..=MAX_WAITING_PER_CONTACT {
        let event = missing(&owner, &root, index);
        send(&mut log, group, senders[0], now(0), event.wire()).unwrap();
    }
    assert_eq!(log.waiting.len(), MAX_WAITING_PER_CONTACT);
    assert_eq!(log.waiting[0].event.id(), missing(&owner, &root, 1).id());
    for (index, sender) in senders[1..].iter().enumerate() {
        for offset in 0..MAX_WAITING_PER_CONTACT {
            let event = missing(
                &owner,
                &root,
                MAX_WAITING_PER_CONTACT + 1 + index * MAX_WAITING_PER_CONTACT + offset,
            );
            send(&mut log, group, *sender, now(0), event.wire()).unwrap();
        }
    }
    assert_eq!(log.waiting.len(), MAX_WAITING);
    assert!(log.waiting.iter().all(|copy| copy.sender != senders[0]));
    // §1's wire cap makes the §7 byte cap unreachable before the count cap.
    assert!(
        log.waiting
            .iter()
            .map(|copy| copy.event.wire().len())
            .sum::<usize>()
            <= MAX_WAITING_BYTES
    );
    send(
        &mut log,
        group,
        senders[0],
        now(MAX_WAIT_MS + 1),
        root.wire(),
    )
    .unwrap();
    assert!(log.waiting.is_empty());
    assert!(log.resolution.accepted.contains(&root.id()));
}

#[test]
fn group_malformed_penalty_and_intake_rate() {
    let owner = identity(1);
    let root = create(&owner);
    let group = id(root.id());
    let sender = owner.id();
    let other = identity(2).id();
    let mut log = Group::default();
    for _ in 0..MALFORMED_LIMIT {
        assert_eq!(
            send(&mut log, group, sender, now(0), &[]).unwrap().verdicts[0].verdict,
            "malformed"
        );
    }
    assert!(
        send(&mut log, group, sender, now(HOUR_MS - 1), root.wire())
            .unwrap_err()
            .to_string()
            .contains("ignored")
    );
    send(&mut log, group, other, now(0), root.wire()).unwrap();
    for _ in 0..BATCH_LIMIT {
        assert_eq!(
            send(&mut log, group, sender, now(HOUR_MS), root.wire())
                .unwrap()
                .verdicts[0]
                .verdict,
            "duplicate"
        );
    }
    assert!(
        send(&mut log, group, sender, now(2 * HOUR_MS - 1), root.wire())
            .unwrap_err()
            .to_string()
            .contains("rate")
    );
    let mut restarted = now(0);
    restarted.start = Uuid::new_v4();
    assert!(send(&mut log, group, sender, restarted, root.wire()).is_ok());
}

#[test]
fn group_bad_signature_before_genuine_copy() {
    let owner = identity(1);
    let root = create(&owner);
    let group = id(root.id());
    let child = Event::sign(
        &owner,
        root.id(),
        &[root.id()],
        EventBody::Add {
            identity: identity(3).public_key(),
            replaces: None,
            label: "friend".into(),
        },
    )
    .unwrap();
    let mut forged = child.wire().to_vec();
    *forged.last_mut().unwrap() ^= 1;
    let sender = identity(2).id();
    let mut log = Group::default();
    for copy in [&forged[..], child.wire()] {
        let result = send(&mut log, group, sender, now(0), copy).unwrap();
        assert_eq!(result.verdicts[0].verdict, "buffered");
    }
    assert_eq!(log.waiting.len(), 2);
    let result = send(&mut log, group, sender, now(0), root.wire()).unwrap();
    assert_eq!(result.dropped, vec![(child.id(), "bad_signature")]);
    assert!(log.waiting.is_empty());
    assert!(log.resolution.accepted.contains(&child.id()));
    assert_eq!(
        send(&mut log, group, sender, now(0), &forged)
            .unwrap()
            .verdicts[0]
            .verdict,
        "duplicate"
    );
    assert_eq!(log.rates[&sender].malformed.len(), 1);
}

fn concurrent_add(owner: &Identity, root: &Event, member: PublicKey, index: usize) -> Event {
    Event::sign(
        owner,
        root.id(),
        &[root.id()],
        EventBody::Add {
            identity: member,
            replaces: None,
            label: format!("member{index}"),
        },
    )
    .unwrap()
}

fn hold(log: &mut Group, event: Event) {
    let arrival = log.next_arrival().unwrap();
    log.held.insert(
        event.id(),
        Held {
            event,
            arrival,
            signature_checked: true,
        },
    );
}

#[test]
fn group_store_keeps_accepted_and_evicts_oldest_rejection() {
    let owner = identity(1);
    let member = identity(2);
    let root = create(&owner);
    let group = id(root.id());
    let mut log = Group::default();
    send(&mut log, group, owner.id(), now(0), root.wire()).unwrap();

    // The first invalid action is older than the second. Both have valid signatures.
    let leave = Event::sign(&owner, root.id(), &[root.id()], EventBody::Leave).unwrap();
    let remove = Event::sign(
        &owner,
        root.id(),
        &[root.id()],
        EventBody::Remove(owner.id()),
    )
    .unwrap();
    for event in [&leave, &remove] {
        assert_eq!(
            send(&mut log, group, owner.id(), now(0), event.wire())
                .unwrap()
                .verdicts[0]
                .verdict,
            "invalid"
        );
    }

    // The bulk fill goes straight into the held set, which bypasses intake: no rate limit, no
    // parent or signature check, no store-limit eviction. Each fill event is validly signed by the
    // owner, so it is marked as already signature-checked, as intake would have left it, and the
    // 4,093 signature checks are skipped. The checks this test is about (eviction order at the
    // full store, refusal when nothing can be evicted) still run through `send` below.
    for index in 0..MAX_STORED - 3 {
        let event = concurrent_add(&owner, &root, member.public_key(), index);
        let arrival = log.next_arrival().unwrap();
        log.held.insert(
            event.id(),
            Held {
                event,
                arrival,
                signature_checked: true,
            },
        );
    }
    log.recompute(root.id());
    assert_eq!(log.held.len(), MAX_STORED);
    assert_eq!(log.resolution.rejected.len(), 2);

    let time = MAX_STORED as u64 * HOUR_MS;
    let first = concurrent_add(&owner, &root, member.public_key(), MAX_STORED);
    send(&mut log, group, owner.id(), now(time), first.wire()).unwrap();
    assert!(!log.held.contains_key(&leave.id()));
    assert!(log.held.contains_key(&remove.id()));
    let second = concurrent_add(&owner, &root, member.public_key(), MAX_STORED + 1);
    send(&mut log, group, owner.id(), now(time), second.wire()).unwrap();
    assert!(!log.held.contains_key(&remove.id()));
    assert_eq!(log.resolution.accepted.len(), MAX_STORED);

    let third = concurrent_add(&owner, &root, member.public_key(), MAX_STORED + 2);
    let refused = send(&mut log, group, owner.id(), now(time), third.wire()).unwrap();
    assert_eq!(refused.verdicts[0].verdict, "refused");
    assert_eq!(refused.verdicts[0].reason, Some("store_full"));
    assert!(log.waiting.is_empty());
}

#[test]
fn group_answer_carries_at_most_twelve_events_and_nothing_for_an_equal_log() {
    let owner = identity(1);
    let member = identity(2);
    let root = create(&owner);
    let group = id(root.id());
    let mut log = Group::default();
    send(&mut log, group, owner.id(), now(0), root.wire()).unwrap();
    // Twenty events after the create event, held directly and marked signature-checked (they are
    // signed by the owner): the answer logic, not intake, is under test.
    for index in 0..20 {
        let event = concurrent_add(&owner, &root, member.public_key(), index);
        let arrival = log.next_arrival().unwrap();
        log.held.insert(
            event.id(),
            Held {
                event,
                arrival,
                signature_checked: true,
            },
        );
    }
    log.recompute(root.id());
    let summary = Payload::GroupHave {
        group_id: group,
        tips: vec![group],
        count: 1,
        digest: [1; 32],
        version_hint: 1,
        after: [0; 32],
    };
    let answer = log.answer(group, &summary, None, &[]);
    assert_eq!(answer["events"].as_array().unwrap().len(), 12);
    assert_eq!(answer["local"], json!(log.summary(group)));
    assert_eq!(
        log.answer(group, &log.summary(group), None, &[])["equal"],
        true
    );
}

#[test]
fn group_answer_pages_by_copies_and_the_next_summary_reaches_the_removal() {
    let owner = identity(1);
    let member = identity(2);
    let root = create(&owner);
    let group = id(root.id());
    let mut log = Group::default();
    send(&mut log, group, owner.id(), now(0), root.wire()).unwrap();
    // Eleven history events, the last of which adds `member`, then its removal.
    let mut parent = root.id();
    for index in 0..11 {
        let added = if index == 10 {
            member.public_key()
        } else {
            identity(10 + index).public_key()
        };
        let event = Event::sign(
            &owner,
            *group.as_bytes(),
            &[parent],
            EventBody::Add {
                identity: added,
                replaces: None,
                label: format!("m{index}"),
            },
        )
        .unwrap();
        parent = event.id();
        hold(&mut log, event);
    }
    let removal = Event::sign(
        &owner,
        *group.as_bytes(),
        &[parent],
        EventBody::Remove(member.id()),
    )
    .unwrap();
    hold(&mut log, removal.clone());
    log.recompute(root.id());
    let removals = log.removals_of(member.id());
    assert_eq!(removals, vec![removal.id()]);
    let ancestry = log.removal_ancestry(&removals);
    let summary = Payload::GroupHave {
        group_id: group,
        tips: vec![group],
        count: 1,
        digest: [1; 32],
        version_hint: 1,
        after: [0; 32],
    };
    let events = |answer: &Value| -> Vec<String> {
        serde_json::from_value(answer["events"].clone()).unwrap()
    };
    let copies = |events: &[String]| {
        group_batches(
            events
                .iter()
                .map(|wire| Event::decode(&URL_SAFE_NO_PAD.decode(wire).unwrap()).unwrap()),
            |event| removals.contains(&event.id()),
        )
        .len()
    };
    let answer = log.answer(group, &summary, Some(&ancestry), &removals);
    let first = events(&answer);
    // The history fills the four copies, so the removal waits for the next page.
    assert_eq!(first.len(), 11);
    assert_eq!(answer["removal"], json!([]));
    assert_eq!(copies(&first), crate::outbox::GROUP_LIVE_PER_PEER);
    let cursor = Event::decode(&URL_SAFE_NO_PAD.decode(first.last().unwrap()).unwrap())
        .unwrap()
        .id();
    let mut next = summary;
    let Payload::GroupHave { after, .. } = &mut next else {
        unreachable!()
    };
    *after = cursor;
    let answer = log.answer(group, &next, Some(&ancestry), &removals);
    assert_eq!(events(&answer), [URL_SAFE_NO_PAD.encode(removal.wire())]);
    assert_eq!(
        answer["removal"],
        json!([URL_SAFE_NO_PAD.encode(removal.wire())])
    );
}

#[test]
fn group_answer_counts_each_removal_as_its_own_copy() {
    let owner = identity(1);
    let root = create(&owner);
    let group = id(root.id());
    let mut log = Group::default();
    send(&mut log, group, owner.id(), now(0), root.wire()).unwrap();
    let mut parent = root.id();
    for index in 0..10 {
        let event = Event::sign(
            &owner,
            *group.as_bytes(),
            &[parent],
            EventBody::Add {
                identity: identity(10 + index).public_key(),
                replaces: None,
                label: format!("m{index}"),
            },
        )
        .unwrap();
        parent = event.id();
        hold(&mut log, event);
    }
    log.recompute(root.id());
    // Two of the first events count as removals: each is a copy of its own.
    let order = export_order(&log);
    let removals: Vec<EventId> = order
        .iter()
        .skip(1)
        .take(2)
        .map(|event| event.id())
        .collect();
    let summary = Payload::GroupHave {
        group_id: group,
        tips: vec![group],
        count: 1,
        digest: [1; 32],
        version_hint: 1,
        after: [0; 32],
    };
    let answer = log.answer(group, &summary, None, &removals);
    let events: Vec<String> = serde_json::from_value(answer["events"].clone()).unwrap();
    let held: Vec<Event> = events
        .iter()
        .map(|wire| Event::decode(&URL_SAFE_NO_PAD.decode(wire).unwrap()).unwrap())
        .collect();
    assert_eq!(
        group_batches(held, |event| removals.contains(&event.id())).len(),
        crate::outbox::GROUP_LIVE_PER_PEER
    );
    assert_eq!(answer["removal"].as_array().unwrap().len(), 2);
}

impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("pw-group-{}", Uuid::new_v4()));
        storage::private_directory(&path).unwrap();
        Self(path)
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Directory(PathBuf);

#[derive(Deserialize)]
struct Transcript {
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    group_id: NodeId,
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

#[test]
fn group_intake_python_transcript() {
    replay_python_transcript(false);
}

#[test]
#[ignore = "full-size packet-by-packet replay; run with --ignored"]
fn group_intake_python_transcript_full_size() {
    replay_python_transcript(true);
}

/// The bytes `Group::save` writes, in a private file, without the disk sync. The replay reopens
/// the file after every packet, and a full disk sync each time costs far more than the replay
/// itself on some machines. The sync and the atomic rename have their own tests in `storage`.
fn save_without_sync(log: &Group, path: &Path, owner: NodeId, group: NodeId) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    file.write_all(&serde_json::to_vec(&log.file(owner, group)).unwrap())
        .unwrap();
}

fn replay_python_transcript(full_size: bool) {
    let input: Transcript = serde_json::from_slice(&fixture("input")).unwrap();
    let output: Value = serde_json::from_slice(&fixture("output")).unwrap();
    let expected_scenarios = output["scenarios"].as_array().unwrap();
    assert_eq!(input.scenarios.len(), expected_scenarios.len());
    let directory = Directory::new();
    let owner = identity(1).id();
    let senders: Vec<_> = (1..=5).map(|seed| identity(seed).id()).collect();
    for (scenario, expected) in input.scenarios.iter().zip(expected_scenarios) {
        assert_eq!(expected["name"], scenario.name);
        assert_eq!(
            scenario.arrivals.len(),
            expected["arrivals"].as_array().unwrap().len()
        );
        // The two largest fixtures are the only ones above `BATCH_LIMIT` events. They replay only
        // in the ignored full-size test: even without reopening the file per packet they take
        // far longer than the rest of the transcript together. The ordinary test replays every
        // other scenario.
        if (scenario.events.len() > BATCH_LIMIT) != full_size {
            continue;
        }
        let path = directory.0.join(format!("{}.json", scenario.group_id));
        let wires: Vec<_> = scenario
            .events
            .iter()
            .map(|event| hex::decode(event).unwrap())
            .collect();
        let default = (0..wires.len()).collect();
        for (replay, order) in std::iter::once(&default)
            .chain(&scenario.arrivals)
            .enumerate()
        {
            let mut log = Group::default();
            let mut dropped = BTreeMap::new();
            let label = format!("{} replay {replay}", scenario.name);
            for (position, &index) in order.iter().enumerate() {
                // Exercise packet-by-packet admission without exhausting a single contact's quota.
                let received = send(
                    &mut log,
                    scenario.group_id,
                    senders[position % senders.len()],
                    now(position as u64 * HOUR_MS / BATCH_LIMIT as u64),
                    &wires[index],
                )
                .unwrap();
                dropped.extend(received.dropped);
                // Reopen the saved file after every packet of the first replay: a scenario of at
                // most `BATCH_LIMIT` events is cheap, and the full-size test does the same for
                // the two large ones.
                if replay == 0 {
                    save_without_sync(&log, &path, owner, scenario.group_id);
                    log = Group::open(&path, owner, scenario.group_id).unwrap();
                }
                if replay == 0 && expected["events"][index]["verdict"] == "malformed" {
                    assert_eq!(
                        received.verdicts[0].verdict, "malformed",
                        "{label} event {index}"
                    );
                    assert_eq!(
                        json!(received.verdicts[0].reason),
                        expected["events"][index]["reason"],
                        "{label} event {index}"
                    );
                }
            }
            let state = &log.resolution;
            assert_eq!(
                json!(
                    state
                        .canonical_order
                        .iter()
                        .map(hex::encode)
                        .collect::<Vec<_>>()
                ),
                expected["canonical_order"],
                "{label}"
            );
            assert_eq!(
                json!(state.members.keys().collect::<Vec<_>>()),
                expected["members"],
                "{label}"
            );
            assert_eq!(json!(state.admins), expected["admins"], "{label}");
            let mut actual = reports::rows(state, &log.gaps());
            // The reference includes dropped-copy diagnostics that have no held copy.
            // An authentic copy can arrive first; its ID then suppresses forged duplicates.
            actual.entry("rejected_event").or_default().extend(
                dropped
                    .iter()
                    .filter(|(id, _)| !log.held.contains_key(*id))
                    .map(|(id, reason)| json!({"event":hex::encode(id),"reason":reason})),
            );
            actual
                .get_mut("rejected_event")
                .unwrap()
                .sort_by(|a, b| a["event"].as_str().cmp(&b["event"].as_str()));
            for (name, rows) in expected["reports"].as_object().unwrap() {
                assert_eq!(
                    actual
                        .get(name.as_str())
                        .map(Vec::as_slice)
                        .unwrap_or_default(),
                    rows.as_array().unwrap(),
                    "{label} report {name}"
                );
            }
            for row in expected["events"].as_array().unwrap() {
                let Some(event_id) = row["id"].as_str() else {
                    continue;
                };
                let event_id: EventId = hex::decode(event_id).unwrap().try_into().unwrap();
                match row["verdict"].as_str().unwrap() {
                    "accepted" => assert!(state.accepted.contains(&event_id), "{label}"),
                    "buffered" => assert!(
                        log.waiting.iter().any(|copy| copy.event.id() == event_id),
                        "{label}"
                    ),
                    "invalid" | "rejected" => match row["reason"].as_str().unwrap() {
                        "bad_signature" if log.held.contains_key(&event_id) => (),
                        why => assert_eq!(
                            state
                                .rejected
                                .get(&event_id)
                                .map(reports::reason)
                                .or_else(|| dropped.get(&event_id).copied()),
                            Some(why),
                            "{label}"
                        ),
                    },
                    "duplicate" => assert!(log.held.contains_key(&event_id), "{label}"),
                    why => panic!("unexpected verdict {why}"),
                }
            }
            if replay != 0 {
                let mut members = Sha256::new();
                for (member, details) in &state.members {
                    members.update(member.as_bytes());
                    members.update([u8::from(details.role == Role::Admin)]);
                }
                assert_eq!(
                    json!({
                        "acc_digest": hex::encode(Sha256::digest(state.accepted.iter().flatten().copied().collect::<Vec<_>>())),
                        "members_digest": hex::encode(members.finalize()),
                        "n_accepted": state.accepted.len(),
                    }),
                    expected["arrivals"][replay - 1],
                    "{label}"
                );
            }
        }
    }
}

#[test]
fn group_retroactive_duel_and_backdated_add() {
    let senior = identity(1);
    let junior = identity(2);
    let extra = identity(3);
    let root = create(&senior);
    let group = id(root.id());
    let add = Event::sign(
        &senior,
        root.id(),
        &[root.id()],
        EventBody::Add {
            identity: junior.public_key(),
            replaces: None,
            label: String::new(),
        },
    )
    .unwrap();
    let promote = Event::sign(
        &senior,
        root.id(),
        &[add.id()],
        EventBody::Promote(junior.id()),
    )
    .unwrap();
    let senior_remove = Event::sign(
        &senior,
        root.id(),
        &[promote.id()],
        EventBody::Remove(junior.id()),
    )
    .unwrap();
    let junior_remove = Event::sign(
        &junior,
        root.id(),
        &[promote.id()],
        EventBody::Remove(senior.id()),
    )
    .unwrap();
    let late_add = Event::sign(
        &junior,
        root.id(),
        &[promote.id()],
        EventBody::Add {
            identity: extra.public_key(),
            replaces: None,
            label: String::new(),
        },
    )
    .unwrap();
    let mut states = Vec::new();
    for (first, second) in [
        (&senior_remove, &junior_remove),
        (&junior_remove, &senior_remove),
    ] {
        let mut log = Group::default();
        for event in [&root, &add, &promote, first] {
            send(&mut log, group, senior.id(), now(0), event.wire()).unwrap();
        }
        let before = log.resolution.clone();
        let previous = reports::rows(&before, &log.gaps());
        send(&mut log, group, senior.id(), now(0), second.wire()).unwrap();
        let current = reports::rows(&log.resolution, &log.gaps());
        if second.id() == senior_remove.id() {
            let changes = reports::changes(
                group,
                &before,
                &log.resolution,
                &previous,
                &current,
                Some(senior.id()),
            );
            assert!(changes.iter().any(|(kind, row)| *kind == "member_added"
                && row["member"] == json!(senior.id())
                && row["retroactive"] == true));
            assert!(changes.iter().any(|(kind, row)| *kind == "member_removed"
                && row["member"] == json!(junior.id())
                && row["retroactive"] == true));
        }
        let intake = send(&mut log, group, junior.id(), now(0), late_add.wire()).unwrap();
        assert_eq!(intake.verdicts[0].reason, Some("attacked"));
        assert!(log.held.contains_key(&late_add.id()));
        states.push(log.resolution);
    }
    assert_eq!(states[0], states[1]);
    assert_eq!(states[0].admins, BTreeSet::from([senior.id()]));
}

#[test]
fn group_file_rejects_unknown_version_and_fields() {
    let owner = identity(1);
    let root = create(&owner);
    let group = id(root.id());
    let directory = Directory::new();
    let path = directory.0.join(format!("{group}.json"));
    let mut log = Group::default();
    send(&mut log, group, owner.id(), now(0), root.wire()).unwrap();
    log.save(&path, owner.id(), group).unwrap();
    assert_eq!(
        Group::open(&path, owner.id(), group).unwrap().resolution,
        log.resolution
    );
    let original: Value = storage::read_private_json(&path, STATE_BYTES)
        .unwrap()
        .unwrap();
    for (field, value) in [("version", json!(99)), ("unknown", json!(true))] {
        let mut changed = original.clone();
        changed[field] = value;
        storage::write_private_state(
            &path,
            owner.id(),
            &serde_json::to_vec(&changed).unwrap(),
            STATE_BYTES,
        )
        .unwrap();
        assert!(Group::open(&path, owner.id(), group).is_err());
    }
}

#[test]
fn group_drained_reversal_uses_its_actual_author_and_marks_only_late_changes() {
    let senior = identity(1);
    let junior = identity(2);
    let root = create(&senior);
    let group = id(root.id());
    let add = concurrent_add(&senior, &root, junior.public_key(), 0);
    let promote = Event::sign(
        &senior,
        root.id(),
        &[add.id()],
        EventBody::Promote(junior.id()),
    )
    .unwrap();
    let junior_remove = Event::sign(
        &junior,
        root.id(),
        &[promote.id()],
        EventBody::Remove(senior.id()),
    )
    .unwrap();
    // The senior's removal needs a parent the receiver has not seen.
    let missing = Event::sign(
        &senior,
        root.id(),
        &[promote.id()],
        EventBody::Add {
            identity: identity(3).public_key(),
            replaces: None,
            label: String::new(),
        },
    )
    .unwrap();
    let senior_remove = Event::sign(
        &senior,
        root.id(),
        &[missing.id()],
        EventBody::Remove(junior.id()),
    )
    .unwrap();
    let mut log = Group::default();
    for event in [&root, &add, &promote, &junior_remove, &senior_remove] {
        send(&mut log, group, junior.id(), now(0), event.wire()).unwrap();
    }
    assert_eq!(log.waiting.len(), 1);
    let before = log.resolution.clone();
    let previous = reports::rows(&before, &log.gaps());
    log.change_authors.clear();
    send(&mut log, group, junior.id(), now(0), missing.wire()).unwrap();
    assert!(log.waiting.is_empty());
    assert_eq!(log.change_authors, BTreeSet::from([senior.id()]));
    let current = reports::rows(&log.resolution, &log.gaps());
    let changes = reports::changes(
        group,
        &before,
        &log.resolution,
        &previous,
        &current,
        log.change_authors.first().copied(),
    );
    let removed = changes
        .iter()
        .find(|(kind, row)| *kind == "member_removed" && row["member"] == json!(junior.id()))
        .unwrap();
    assert_eq!(removed.1["by"], json!(senior.id()));
    assert_eq!(removed.1["retroactive"], true);
    let unrelated = changes
        .iter()
        .find(|(kind, row)| *kind == "member_added" && row["member"] == json!(identity(3).id()))
        .unwrap();
    assert!(unrelated.1.get("retroactive").is_none());
}

#[tokio::test]
async fn group_unknown_ingest_refuses_without_file_and_list_skips_unreadable() {
    let directory = Directory::new();
    let (service, _state_lock, owner, contacts) = testing_service(&directory);
    let root = create(&owner);
    let group = id(root.id());
    let member = identity(2);
    let child = concurrent_add(&owner, &root, member.public_key(), 0);
    let run_ingest = |event: &Event| {
        service.request(
            Arc::clone(&owner),
            Arc::clone(&contacts),
            Some(group),
            Operation::Ingest {
                sender: member.id(),
                events: vec![hex::encode(event.wire())],
            },
            |_| false,
            |_, _| {},
        )
    };
    assert!(
        run_ingest(&child)
            .await
            .unwrap_err()
            .to_string()
            .contains("create")
    );
    assert!(!service.directory.join(format!("{group}.json")).exists());
    run_ingest(&root).await.unwrap();

    let unrelated = id(Sha256::digest(b"unreadable").into());
    let path = service.directory.join(format!("{unrelated}.json"));
    storage::write_private_state(&path, owner.id(), b"{}", STATE_BYTES).unwrap();
    let notices = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&notices);
    let list = service
        .request(
            owner,
            contacts,
            None,
            Operation::List { start: 0 },
            |_| false,
            move |event, row| sink.lock().unwrap().push((event.to_owned(), row)),
        )
        .await
        .unwrap();
    assert_eq!(
        list["groups"],
        json!([{"group":group,"name":"Test","owner_is_member":true,
            "key_changes_pending":0,"missing":0}])
    );
    assert!(
        notices
            .lock()
            .unwrap()
            .iter()
            .any(|(event, row)| event == "group_state_unreadable"
                && row["group"] == json!(unrelated))
    );
}

type TestContacts = Arc<RwLock<HashMap<NodeId, PublicKey>>>;

fn testing_service(
    directory: &Directory,
) -> (Groups, Arc<std::fs::File>, Arc<Identity>, TestContacts) {
    let control = directory.0.join("control");
    let lock = Arc::new(std::fs::File::create(directory.0.join("control.lock")).unwrap());
    let mut service = Groups::new(&control, identity(1).id(), false).unwrap();
    service.bind_state_lock(&lock);
    let member = identity(2);
    let contacts = Arc::new(RwLock::new(HashMap::from([(
        member.id(),
        member.public_key(),
    )])));
    (service, lock, Arc::new(identity(1)), contacts)
}

#[tokio::test]
#[ignore = "manual request timings"]
async fn group_request_timings_4096() {
    let directory = Directory::new();
    let (service, _state_lock, owner, contacts) = testing_service(&directory);
    let root = create(&owner);
    let group = id(root.id());
    let parent = root.id();
    let member = identity(2);
    let mut log = Group::default();
    // The intake test exercises the limit independently. Here we only need a cold state file.
    for (arrival, event) in std::iter::once(root.clone())
        .chain(
            (1..MAX_STORED).map(|index| concurrent_add(&owner, &root, member.public_key(), index)),
        )
        .enumerate()
    {
        log.held.insert(
            event.id(),
            Held {
                event,
                arrival: arrival as u64,
                signature_checked: true,
            },
        );
    }
    let path = service.directory.join(format!("{group}.json"));
    log.save(&path, owner.id(), group).unwrap();

    for operation in ["show", "export", "duplicate", "new", "rate_limited"] {
        if operation == "rate_limited" {
            let wall = crate::outbox::now_ms().unwrap();
            log.rates.insert(
                member.id(),
                Rate {
                    batches: VecDeque::from(vec![wall; BATCH_LIMIT]),
                    ..Rate::default()
                },
            );
            log.save(&path, owner.id(), group).unwrap();
        }
        let mut timings = Vec::new();
        for run in 0..3 {
            let command = match operation {
                "show" => Operation::Show { start: 0 },
                "export" => Operation::Export { start: 0 },
                "new" => {
                    let event = Event::sign(
                        &owner,
                        root.id(),
                        &[parent],
                        EventBody::Add {
                            identity: member.public_key(),
                            replaces: None,
                            label: format!("overflow{run}"),
                        },
                    )
                    .unwrap();
                    Operation::Ingest {
                        sender: member.id(),
                        events: vec![hex::encode(event.wire())],
                    }
                }
                _ => Operation::Ingest {
                    sender: member.id(),
                    events: vec![hex::encode(root.wire())],
                },
            };
            let started = Instant::now();
            let result = service
                .request(
                    Arc::clone(&owner),
                    Arc::clone(&contacts),
                    Some(group),
                    command,
                    |_| false,
                    |_, _| {},
                )
                .await;
            timings.push(started.elapsed().as_secs_f64());
            if operation == "rate_limited" {
                assert!(result.unwrap_err().to_string().contains("rate"));
            } else {
                result.unwrap();
            }
        }
        println!("{operation} {MAX_STORED} {timings:?}");
    }
}

#[test]
fn group_rechecks_held_unverified_copies_after_ancestry_returns() {
    let owner = identity(1);
    let member = identity(2);
    let root = create(&owner);
    let group = id(root.id());
    let parent = concurrent_add(&owner, &root, member.public_key(), 0);
    let child = Event::sign(
        &owner,
        root.id(),
        &[parent.id()],
        EventBody::Promote(member.id()),
    )
    .unwrap();
    let mut forged = child.wire().to_vec();
    *forged.last_mut().unwrap() ^= 1;

    let directory = Directory::new();
    let path = directory.0.join(format!("{group}.json"));
    for copy in [child.wire(), &forged] {
        let mut log = Group::default();
        send(&mut log, group, owner.id(), now(0), root.wire()).unwrap();
        // Model a retained unchecked copy whose prior events are no longer in the file.
        log.held.insert(
            child.id(),
            Held {
                event: Event::decode(copy).unwrap(),
                arrival: 2,
                signature_checked: false,
            },
        );
        log.save(&path, owner.id(), group).unwrap();

        let mut log = Group::open(&path, owner.id(), group).unwrap();
        assert!(!log.held[&child.id()].signature_checked);
        send(&mut log, group, owner.id(), now(0), parent.wire()).unwrap();
        assert_eq!(
            log.held[&child.id()].signature_checked,
            copy == child.wire()
        );
        let verdict = send(&mut log, group, owner.id(), now(0), child.wire()).unwrap();
        assert_eq!(
            verdict.verdicts[0].verdict,
            if copy == child.wire() {
                "duplicate"
            } else {
                "accepted"
            }
        );
        assert!(log.held[&child.id()].signature_checked);
        assert_eq!(log.held[&child.id()].event.wire(), child.wire());
        let duplicate = send(&mut log, group, owner.id(), now(0), &forged).unwrap();
        assert_eq!(duplicate.verdicts[0].verdict, "duplicate");
    }
}

fn add_event(author: &Identity, root: &Event, parents: &[EventId], member: PublicKey) -> Event {
    Event::sign(
        author,
        root.id(),
        parents,
        EventBody::Add {
            identity: member,
            replaces: None,
            label: "member".into(),
        },
    )
    .unwrap()
}

#[test]
fn group_only_an_accepted_introduction_makes_a_sender_eligible() {
    let owner = identity(1);
    let junior = identity(2);
    let waiting = identity(3);
    let outsider = identity(4);
    let guest = identity(5);
    let root = create(&owner);
    let group = id(root.id());
    let mut log = Group::default();
    send(&mut log, group, owner.id(), now(0), root.wire()).unwrap();
    // The creator is named by the create event, which the resolver accepted.
    assert!(log.knows_member(owner.id()));

    // An add whose parents are missing waits: it names nobody yet.
    let missing_parent = [Sha256::digest(b"missing").into()];
    let held_back = add_event(&owner, &root, &missing_parent, waiting.public_key());
    let verdict = send(&mut log, group, owner.id(), now(0), held_back.wire()).unwrap();
    assert_eq!(verdict.verdicts[0].verdict, "buffered");
    assert_eq!(log.waiting.len(), 1);
    assert!(!log.knows_member(waiting.id()));
    assert!(!known_for(&log, None).introduced.contains(&waiting.id()));

    // An add by a member who is not an admin is rejected: it names nobody either.
    let first = add_event(&owner, &root, &[root.id()], junior.public_key());
    send(&mut log, group, owner.id(), now(0), first.wire()).unwrap();
    assert!(log.knows_member(junior.id()));
    let by_junior = add_event(&junior, &root, &[first.id()], outsider.public_key());
    let verdict = send(&mut log, group, junior.id(), now(0), by_junior.wire()).unwrap();
    assert!(matches!(
        verdict.verdicts[0].verdict,
        "invalid" | "rejected"
    ));
    assert!(log.held.contains_key(&by_junior.id()));
    assert!(!log.knows_member(outsider.id()));
    assert!(!known_for(&log, None).introduced.contains(&outsider.id()));

    // An accepted add keeps naming its person after the person was removed again.
    let second = add_event(&owner, &root, &[first.id()], guest.public_key());
    send(&mut log, group, owner.id(), now(0), second.wire()).unwrap();
    let removal = Event::sign(
        &owner,
        root.id(),
        &[second.id()],
        EventBody::Remove(guest.id()),
    )
    .unwrap();
    send(&mut log, group, owner.id(), now(0), removal.wire()).unwrap();
    assert!(!log.resolution.members.contains_key(&guest.id()));
    assert!(log.knows_member(guest.id()));
    assert!(known_for(&log, None).introduced.contains(&guest.id()));
}

fn with_after(summary: Payload, cursor: EventId) -> Payload {
    let Payload::GroupHave {
        group_id,
        tips,
        count,
        digest,
        version_hint,
        ..
    } = summary
    else {
        panic!("not a summary");
    };
    Payload::GroupHave {
        group_id,
        tips,
        count,
        digest,
        version_hint,
        after: cursor,
    }
}

/// More than eight childless events: the summary lists only the eight smallest, so the answer
/// cannot tell which of the others the asker holds. Without a cursor it keeps sending the same
/// first twelve.
#[test]
fn group_page_cursor_reaches_an_event_beyond_the_first_answer_page() {
    let owner = identity(1);
    let member = identity(2);
    let root = create(&owner);
    let group = id(root.id());
    let mut events: Vec<_> = (0..31)
        .map(|index| concurrent_add(&owner, &root, member.public_key(), index))
        .collect();
    // The event with the largest ID comes last in the canonical order, behind every childless
    // event the asker holds and does not list.
    events.sort_by_key(Event::id);
    let extra = events.pop().unwrap();
    let fill = |log: &mut Group, events: &[&Event]| {
        send(log, group, owner.id(), now(0), root.wire()).unwrap();
        for event in events {
            send(log, group, owner.id(), now(0), event.wire()).unwrap();
        }
    };
    let mut sender = Group::default();
    fill(
        &mut sender,
        &events.iter().chain([&extra]).collect::<Vec<_>>(),
    );
    let Payload::GroupHave { tips, .. } = sender.summary(group) else {
        panic!("not a summary");
    };
    assert_eq!(tips.len(), pathweft_core::group::MAX_PARENTS);
    assert!(sender.held.len() - 1 > pathweft_core::group::MAX_PARENTS);

    let walk = |use_cursor: bool| -> Option<usize> {
        let mut asker = Group::default();
        fill(&mut asker, &events.iter().collect::<Vec<_>>());
        let mut cursor = [0; 32];
        for round in 0..4_u64 {
            let summary = with_after(asker.summary(group), cursor);
            let answer = sender.answer(group, &summary, None, &[]);
            let page: Vec<Vec<u8>> = answer["events"]
                .as_array()
                .unwrap()
                .iter()
                .map(|wire| URL_SAFE_NO_PAD.decode(wire.as_str().unwrap()).unwrap())
                .collect();
            if page.is_empty() {
                return None;
            }
            for wire in &page {
                // A new sender each round keeps the hourly batch limit out of the way.
                send(
                    &mut asker,
                    group,
                    identity(9).id(),
                    now(round * HOUR_MS),
                    wire,
                )
                .unwrap();
            }
            if use_cursor {
                cursor = Event::decode(page.last().unwrap()).unwrap().id();
            }
            if asker.held.contains_key(&extra.id()) {
                return Some(page.len());
            }
        }
        None
    };
    assert!(
        walk(false).is_none(),
        "without a cursor the page never moves"
    );
    assert!(walk(true).is_some());
}

#[test]
fn group_page_cursor_wraps_once_when_nothing_is_left_behind_it() {
    let owner = identity(1);
    let member = identity(2);
    let root = create(&owner);
    let group = id(root.id());
    let mut log = Group::default();
    send(&mut log, group, owner.id(), now(0), root.wire()).unwrap();
    let mut events: Vec<_> = (0..5)
        .map(|index| concurrent_add(&owner, &root, member.public_key(), index))
        .collect();
    events.sort_by_key(Event::id);
    for event in &events {
        send(&mut log, group, owner.id(), now(0), event.wire()).unwrap();
    }
    let summary = Payload::GroupHave {
        group_id: group,
        tips: Vec::new(),
        count: 1,
        digest: [3; 32],
        version_hint: 1,
        after: events.last().unwrap().id(),
    };
    // The cursor is on the last event: the answer starts again from the front, once.
    let answer = log.answer(group, &summary, None, &[]);
    assert_eq!(answer["events"].as_array().unwrap().len(), 6);
    // An unknown cursor means the start as well.
    let unknown = with_after(summary, [7; 32]);
    assert_eq!(
        log.answer(group, &unknown, None, &[])["events"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
}

#[test]
fn group_index_is_read_from_folder_names_and_creates_nothing() {
    let directory = Directory::new();
    // No group folder: an empty index, and the folder is not created.
    let service = Groups::new(&directory.0.join("control"), identity(1).id(), false).unwrap();
    assert!(!service.directory.exists());
    assert!(!service.knows_group(id(Sha256::digest(b"none").into())));
    // A group file and an unrelated file: only the group's name is in the index.
    storage::private_directory(&service.directory).unwrap();
    let held = id(Sha256::digest(b"held").into());
    std::fs::write(service.directory.join(format!("{held}.json")), b"{}").unwrap();
    std::fs::write(service.directory.join("notes.txt"), b"x").unwrap();
    std::fs::write(service.directory.join("not-an-id.json"), b"x").unwrap();
    let reopened = Groups::new(&directory.0.join("control"), identity(1).id(), false).unwrap();
    assert!(reopened.knows_group(held));
    assert_eq!(reopened.held.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn group_network_payload_for_an_unknown_group_costs_no_lock_and_no_thread() {
    let directory = Directory::new();
    let (service, _state_lock, owner, contacts) = testing_service(&directory);
    let sender = identity(2);
    let unknown = id(Sha256::digest(b"unknown").into());
    let summary = Payload::GroupHave {
        group_id: unknown,
        tips: Vec::new(),
        count: 1,
        digest: [1; 32],
        version_hint: 1,
        after: [0; 32],
    };
    let operations = [
        Operation::NetworkEvents {
            sender: sender.id(),
            events: vec!["AA".into()],
        },
        Operation::NetworkHave {
            sender: sender.id(),
            summary,
            answer: false,
        },
        Operation::Summary { peer: sender.id() },
        Operation::Owed,
    ];
    for operation in operations {
        let value = service
            .request(
                Arc::clone(&owner),
                Arc::clone(&contacts),
                Some(unknown),
                operation,
                |_| false,
                |_, _| {},
            )
            .await
            .unwrap();
        assert_eq!(value, json!({"drop":"unknown_group"}));
    }
    assert_eq!(service.lock_wait_count(), 0);
    assert_eq!(service.blocking_count(), 0);
    assert!(service.gate.rows.lock().unwrap().is_empty());
    assert!(service.have_gate.rows.lock().unwrap().is_empty());
    assert!(!service.directory.exists());
}

#[tokio::test]
async fn group_known_members_change_only_after_a_successful_save() {
    let directory = Directory::new();
    let (service, _state_lock, owner, contacts) = testing_service(&directory);
    let member = identity(2);
    let created = service
        .request(
            Arc::clone(&owner),
            Arc::clone(&contacts),
            None,
            Operation::Create {
                name: "Test".into(),
                channel: "example.team".parse().unwrap(),
            },
            |_| false,
            |_, _| {},
        )
        .await
        .unwrap();
    let group: NodeId = serde_json::from_value(created["group"].clone()).unwrap();
    let path = service.directory.join(format!("{group}.json"));
    // A directory where the temporary file belongs makes the next save fail.
    std::fs::create_dir(storage::temporary_path(&path, owner.id())).unwrap();
    let add = Operation::Write(EventBody::Add {
        identity: member.public_key(),
        replaces: None,
        label: "member".into(),
    });
    let failed = service
        .request(
            Arc::clone(&owner),
            Arc::clone(&contacts),
            Some(group),
            add,
            |_| false,
            |_, _| {},
        )
        .await;
    assert!(failed.is_err());
    {
        let known = service.known.lock().unwrap();
        let known = &known[&group];
        assert!(!known.members.contains(&member.id()));
        assert!(!known.introduced.contains(&member.id()));
        assert!(known.members.contains(&owner.id()));
    }
    // The file is as it was, too.
    let log = Group::open(&path, owner.id(), group).unwrap();
    assert!(!log.resolution.members.contains_key(&member.id()));
}

async fn run_op(
    service: &Groups,
    owner: &Arc<Identity>,
    contacts: &TestContacts,
    group: Option<NodeId>,
    operation: Operation,
) -> Result<Value> {
    service
        .request(
            Arc::clone(owner),
            Arc::clone(contacts),
            group,
            operation,
            |_| false,
            |_, _| {},
        )
        .await
}

fn owed_rows(value: &Value, peer: NodeId) -> Vec<String> {
    value["peers"][peer.to_string()]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| row["id"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn group_owed_marks_are_saved_listed_settled_bounded_and_pruned() {
    let directory = Directory::new();
    let (service, _state_lock, owner, contacts) = testing_service(&directory);
    let member = identity(2);
    let created = run_op(
        &service,
        &owner,
        &contacts,
        None,
        Operation::Create {
            name: "Test".into(),
            channel: "example.team".parse().unwrap(),
        },
    )
    .await
    .unwrap();
    let group: NodeId = serde_json::from_value(created["group"].clone()).unwrap();
    let wrote = run_op(
        &service,
        &owner,
        &contacts,
        Some(group),
        Operation::Write(EventBody::Add {
            identity: member.public_key(),
            replaces: None,
            label: "member".into(),
        }),
    )
    .await
    .unwrap();
    let event = wrote["event"].as_str().unwrap().to_owned();
    assert_eq!(wrote["publish"]["events"], json!([event]));

    // The mark is part of the saved log: a fresh service on the same folder finds it.
    let fresh = Groups::new(&directory.0.join("control"), identity(1).id(), false).unwrap();
    let mut fresh = fresh;
    fresh.bind_state_lock(&_state_lock);
    let groups = run_op(&fresh, &owner, &contacts, None, Operation::OwedGroups)
        .await
        .unwrap();
    assert_eq!(groups, json!([group]));
    let owed = run_op(&fresh, &owner, &contacts, Some(group), Operation::Owed)
        .await
        .unwrap();
    assert_eq!(owed_rows(&owed, member.id()), vec![event.clone()]);
    assert!(owed["peers"][member.id().to_string()][0]["wire"].is_string());

    // Settled marks are gone, in the file too.
    run_op(
        &fresh,
        &owner,
        &contacts,
        Some(group),
        Operation::Settle {
            peers: vec![member.id()],
            events: vec![event],
        },
    )
    .await
    .unwrap();
    let owed = run_op(&fresh, &owner, &contacts, Some(group), Operation::Owed)
        .await
        .unwrap();
    assert!(owed_rows(&owed, member.id()).is_empty());
    assert_eq!(
        run_op(&fresh, &owner, &contacts, None, Operation::OwedGroups)
            .await
            .unwrap(),
        json!([])
    );
    let path = fresh.directory.join(format!("{group}.json"));
    assert!(!std::fs::read_to_string(&path).unwrap().contains("\"owed\""));

    // More than twelve owed events: the oldest marks go. A contact that is no longer pinned and
    // an event that is no longer held lose theirs when the list is read.
    let mut log = Group::open(&path, owner.id(), group).unwrap();
    for index in 0..OWED_EVENTS + 3 {
        log.owe(member.id(), [index as u8 + 1; 32]);
    }
    assert_eq!(log.owed[&member.id()].len(), OWED_EVENTS);
    assert_eq!(log.owed[&member.id()][0], [4; 32]);
    log.owe(member.id(), *group.as_bytes());
    log.save(&path, owner.id(), group).unwrap();
    let owed = run_op(&fresh, &owner, &contacts, Some(group), Operation::Owed)
        .await
        .unwrap();
    // Only the create event is held: every other mark was for an event the log does not have.
    assert_eq!(
        owed_rows(&owed, member.id()),
        vec![hex::encode(group.as_bytes())]
    );
    contacts.write().unwrap().remove(&member.id());
    let owed = run_op(&fresh, &owner, &contacts, Some(group), Operation::Owed)
        .await
        .unwrap();
    assert!(owed["peers"].as_object().unwrap().is_empty());
    assert_eq!(
        run_op(&fresh, &owner, &contacts, None, Operation::OwedGroups)
            .await
            .unwrap(),
        json!([])
    );
}

#[tokio::test]
async fn group_a_block_while_waiting_for_the_lock_stops_the_payload() {
    let directory = Directory::new();
    let (service, _state_lock, owner, contacts) = testing_service(&directory);
    let root = create(&owner);
    let group = id(root.id());
    let member = identity(2);
    service
        .request(
            Arc::clone(&owner),
            Arc::clone(&contacts),
            Some(group),
            Operation::Ingest {
                sender: member.id(),
                events: vec![hex::encode(root.wire())],
            },
            |_| false,
            |_, _| {},
        )
        .await
        .unwrap();
    let path = service.directory.join(format!("{group}.json"));
    let before = std::fs::read(&path).unwrap();
    let blocked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let held = service.hold_lock(group).await;
    let waits = service.lock_wait_count();
    let child = concurrent_add(&owner, &root, member.public_key(), 0);
    let payload = service.request(
        Arc::clone(&owner),
        Arc::clone(&contacts),
        Some(group),
        Operation::NetworkEvents {
            sender: owner.id(),
            events: vec![URL_SAFE_NO_PAD.encode(child.wire())],
        },
        {
            let blocked = Arc::clone(&blocked);
            move |_| blocked.load(Ordering::SeqCst)
        },
        |_, _| {},
    );
    let (value, ()) = tokio::join!(payload, async {
        while service.lock_wait_count() == waits {
            tokio::task::yield_now().await;
        }
        // The payload now waits at the lock: block the sender, then let it go on.
        blocked.store(true, Ordering::SeqCst);
        drop(held);
    });
    assert_eq!(value.unwrap(), json!({"drop":"blocked"}));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

/// B's tips, as its next own event would cite them.
fn tips(path: &Path, owner: NodeId, group: NodeId) -> Vec<EventId> {
    let log = Group::open(path, owner, group).unwrap();
    log.resolution
        .next_parents(log.held.values().map(|held| &held.event))
}

/// E-70 (D-65): a removal that a network intake newly accepts is owed, once, to the removed member
/// when they are a pinned contact here and this node is a member; a removed contact's summary is
/// answered only from its removal and what that cites, never with this node's own summary.
#[tokio::test]
async fn group_a_removal_is_owed_to_the_removed_contact_and_answered_only_up_to_it() {
    let directory = Directory::new();
    // This node is identity 1 (B); identity 2 (R) is its pinned contact.
    let (service, _state_lock, owner, contacts) = testing_service(&directory);
    let (removed, admin, other, later, stranger) = (
        identity(2),
        identity(3),
        identity(4),
        identity(5),
        identity(6),
    );
    let created = run_op(
        &service,
        &owner,
        &contacts,
        None,
        Operation::Create {
            name: "Test".into(),
            channel: "example.team".parse().unwrap(),
        },
    )
    .await
    .unwrap();
    let group: NodeId = serde_json::from_value(created["group"].clone()).unwrap();
    let path = service.directory.join(format!("{group}.json"));
    let op = |operation| run_op(&service, &owner, &contacts, Some(group), operation);
    let add = |member: &Identity| {
        Operation::Write(EventBody::Add {
            identity: member.public_key(),
            replaces: None,
            label: "member".into(),
        })
    };
    op(add(&admin)).await.unwrap();
    op(Operation::Write(EventBody::Promote(admin.id())))
        .await
        .unwrap();
    let added = op(add(&removed)).await.unwrap();
    // This node's own add of R was owed to R until its copy was queued, as in the node.
    op(Operation::Settle {
        peers: vec![removed.id()],
        events: vec![added["event"].as_str().unwrap().to_owned()],
    })
    .await
    .unwrap();
    // What R holds: everything so far.
    let held_by_r: Vec<Vec<u8>> = {
        let log = Group::open(&path, owner.id(), group).unwrap();
        export_order(&log)
            .iter()
            .map(|event| event.wire().to_vec())
            .collect()
    };
    let mut r_log = Group::default();
    for wire in &held_by_r {
        send(&mut r_log, group, owner.id(), now(0), wire).unwrap();
    }
    let from_admin = |event: &Event| Operation::NetworkEvents {
        sender: admin.id(),
        events: vec![URL_SAFE_NO_PAD.encode(event.wire())],
    };
    let sign = |body: EventBody| {
        Event::sign(
            &admin,
            *group.as_bytes(),
            &tips(&path, owner.id(), group),
            body,
        )
        .unwrap()
    };

    // The admin adds D (no removal: nothing owed), then removes R, citing D's add.
    let add_other = sign(EventBody::Add {
        identity: other.public_key(),
        replaces: None,
        label: "d".into(),
    });
    assert_eq!(
        op(from_admin(&add_other)).await.unwrap()["pass_on"],
        json!([])
    );
    let removal = sign(EventBody::Remove(removed.id()));
    assert!(removal.parents().contains(&add_other.id()));
    let taken = op(from_admin(&removal)).await.unwrap();
    assert_eq!(taken["pass_on"], json!([removed.id()]), "{taken}");
    let owed = op(Operation::Owed).await.unwrap();
    assert_eq!(
        owed_rows(&owed, removed.id()),
        vec![hex::encode(removal.id())]
    );
    // A repeat of the removal and a later event owe nothing new.
    assert_eq!(
        op(from_admin(&removal)).await.unwrap()["pass_on"],
        json!([])
    );
    let add_later = sign(EventBody::Add {
        identity: later.public_key(),
        replaces: None,
        label: "later".into(),
    });
    assert!(add_later.parents().contains(&removal.id()));
    assert_eq!(
        op(from_admin(&add_later)).await.unwrap()["pass_on"],
        json!([])
    );
    let owed = op(Operation::Owed).await.unwrap();
    assert_eq!(
        owed_rows(&owed, removed.id()),
        vec![hex::encode(removal.id())]
    );
    // D is no contact here: removing D owes nothing.
    let remove_other = sign(EventBody::Remove(other.id()));
    assert_eq!(
        op(from_admin(&remove_other)).await.unwrap()["pass_on"],
        json!([])
    );

    // R asks with its summary: never "equal", and the answer is D's add and R's removal only,
    // without this node's own summary, also when R's summary names a tip unknown here.
    let have = |summary: Payload| Operation::NetworkHave {
        sender: removed.id(),
        summary,
        answer: false,
    };
    let answer = |summary: Payload| Operation::NetworkHave {
        sender: removed.id(),
        summary,
        answer: true,
    };
    let summary = r_log.summary(group);
    assert_eq!(
        op(have(summary.clone())).await.unwrap(),
        json!({"equal":false})
    );
    let expected = json!([
        URL_SAFE_NO_PAD.encode(add_other.wire()),
        URL_SAFE_NO_PAD.encode(removal.wire())
    ]);
    let answered = op(answer(summary.clone())).await.unwrap();
    assert_eq!(answered["events"], expected, "{answered}");
    assert!(answered["have"].is_null(), "{answered}");
    let Payload::GroupHave {
        group_id,
        mut tips,
        count,
        digest,
        version_hint,
        after,
    } = summary.clone()
    else {
        unreachable!()
    };
    tips.push(id([9; 32]));
    tips.sort();
    let unknown = Payload::GroupHave {
        group_id,
        tips,
        count,
        digest,
        version_hint,
        after,
    };
    let answered = op(answer(unknown)).await.unwrap();
    assert_eq!(answered["events"], expected, "{answered}");
    assert!(answered["have"].is_null(), "{answered}");
    // A member's summary still gets the whole log, and this node's summary for an unknown tip.
    let member = Operation::NetworkHave {
        sender: admin.id(),
        summary: summary.clone(),
        answer: true,
    };
    let full = op(member).await.unwrap();
    assert!(full["events"].as_array().unwrap().len() > 2, "{full}");
    // This node never announces the group to R, and a stranger's summary is dropped.
    assert_eq!(
        op(Operation::Summary { peer: removed.id() }).await.unwrap(),
        json!({"drop":"non_member"})
    );
    let stranger_have = Operation::NetworkHave {
        sender: stranger.id(),
        summary: summary.clone(),
        answer: false,
    };
    assert_eq!(
        op(stranger_have).await.unwrap(),
        json!({"drop":"non_member"})
    );
    // D was removed too but is no contact here: its summary is dropped, not answered.
    let other_have = Operation::NetworkHave {
        sender: other.id(),
        summary: summary.clone(),
        answer: true,
    };
    assert_eq!(op(other_have).await.unwrap(), json!({"drop":"non_member"}));

    // Once this node is no member itself, it neither owes nor answers a removed member.
    let remove_owner = sign(EventBody::Remove(owner.id()));
    op(from_admin(&remove_owner)).await.unwrap();
    assert_eq!(
        op(have(summary.clone())).await.unwrap(),
        json!({"drop":"non_member"})
    );
    assert_eq!(
        op(answer(summary)).await.unwrap(),
        json!({"drop":"non_member"})
    );
}

/// E-70 setup: this node (B, identity 1) created a group, made admins of A (3) and E (7), and
/// added R (2, its pinned contact), whose add it has passed on. Returns the group and its file.
async fn removal_rig(
    service: &Groups,
    owner: &Arc<Identity>,
    contacts: &TestContacts,
) -> (NodeId, PathBuf) {
    let created = run_op(
        service,
        owner,
        contacts,
        None,
        Operation::Create {
            name: "Test".into(),
            channel: "example.team".parse().unwrap(),
        },
    )
    .await
    .unwrap();
    let group: NodeId = serde_json::from_value(created["group"].clone()).unwrap();
    let op = |operation| run_op(service, owner, contacts, Some(group), operation);
    let add = |member: &Identity| {
        Operation::Write(EventBody::Add {
            identity: member.public_key(),
            replaces: None,
            label: "member".into(),
        })
    };
    for admin in [identity(3), identity(7)] {
        op(add(&admin)).await.unwrap();
        op(Operation::Write(EventBody::Promote(admin.id())))
            .await
            .unwrap();
    }
    let added = op(add(&identity(2))).await.unwrap();
    op(Operation::Settle {
        peers: vec![identity(2).id()],
        events: vec![added["event"].as_str().unwrap().to_owned()],
    })
    .await
    .unwrap();
    let path = service.directory.join(format!("{group}.json"));
    (group, path)
}

/// `author`'s event citing `parents`, as a network batch from `author`.
fn batch_of(
    author: &Identity,
    group: NodeId,
    parents: &[EventId],
    body: EventBody,
) -> (Event, Operation) {
    let event = Event::sign(author, *group.as_bytes(), parents, body).unwrap();
    let operation = Operation::NetworkEvents {
        sender: author.id(),
        events: vec![URL_SAFE_NO_PAD.encode(event.wire())],
    };
    (event, operation)
}

/// E-70 review M1: a passed-on removal still owed when R is added again is dropped, not sent:
/// on its own it would make R count itself out of a group it belongs to. A later removal of R is
/// owed again.
#[tokio::test]
async fn group_a_removal_owed_to_a_member_added_again_is_dropped() {
    let directory = Directory::new();
    let (service, _state_lock, owner, contacts) = testing_service(&directory);
    let (removed, admin) = (identity(2), identity(3));
    let (group, path) = removal_rig(&service, &owner, &contacts).await;
    let op = |operation| run_op(&service, &owner, &contacts, Some(group), operation);
    let (removal, intake) = batch_of(
        &admin,
        group,
        &tips(&path, owner.id(), group),
        EventBody::Remove(removed.id()),
    );
    assert_eq!(op(intake).await.unwrap()["pass_on"], json!([removed.id()]));
    assert_eq!(
        owed_rows(&op(Operation::Owed).await.unwrap(), removed.id()),
        vec![hex::encode(removal.id())]
    );
    // The admin adds R again before the copy went out (R blocked here, or no room).
    let (_, intake) = batch_of(
        &admin,
        group,
        &tips(&path, owner.id(), group),
        EventBody::Add {
            identity: removed.public_key(),
            replaces: None,
            label: "again".into(),
        },
    );
    assert_eq!(op(intake).await.unwrap()["pass_on"], json!([]));
    assert!(
        Group::open(&path, owner.id(), group)
            .unwrap()
            .resolution
            .members
            .contains_key(&removed.id())
    );
    let owed = op(Operation::Owed).await.unwrap();
    assert_eq!(
        owed_rows(&owed, removed.id()),
        Vec::<String>::new(),
        "{owed}"
    );
    assert!(
        Group::open(&path, owner.id(), group)
            .unwrap()
            .owed
            .is_empty(),
        "the dropped mark was not saved"
    );
    // A new removal of R is owed as usual.
    let (again, intake) = batch_of(
        &admin,
        group,
        &tips(&path, owner.id(), group),
        EventBody::Remove(removed.id()),
    );
    assert_eq!(op(intake).await.unwrap()["pass_on"], json!([removed.id()]));
    assert_eq!(
        owed_rows(&op(Operation::Owed).await.unwrap(), removed.id()),
        vec![hex::encode(again.id())]
    );
}

/// E-70 review M1: a passed-on removal still owed when it loses a conflict (admin E demotes A
/// concurrently, which attacks A's removal) is dropped, not sent.
#[tokio::test]
async fn group_a_removal_owed_that_loses_a_conflict_is_dropped() {
    let directory = Directory::new();
    let (service, _state_lock, owner, contacts) = testing_service(&directory);
    let (removed, admin, other_admin) = (identity(2), identity(3), identity(7));
    let (group, path) = removal_rig(&service, &owner, &contacts).await;
    let op = |operation| run_op(&service, &owner, &contacts, Some(group), operation);
    let before = tips(&path, owner.id(), group);
    let (removal, intake) = batch_of(&admin, group, &before, EventBody::Remove(removed.id()));
    let (_, demotion) = batch_of(&other_admin, group, &before, EventBody::Demote(admin.id()));
    assert_eq!(op(intake).await.unwrap()["pass_on"], json!([removed.id()]));
    assert_eq!(
        owed_rows(&op(Operation::Owed).await.unwrap(), removed.id()),
        vec![hex::encode(removal.id())]
    );
    assert_eq!(op(demotion).await.unwrap()["pass_on"], json!([]));
    let log = Group::open(&path, owner.id(), group).unwrap();
    assert!(!log.resolution.accepted.contains(&removal.id()));
    assert!(log.resolution.members.contains_key(&removed.id()));
    let owed = op(Operation::Owed).await.unwrap();
    assert_eq!(
        owed_rows(&owed, removed.id()),
        Vec::<String>::new(),
        "{owed}"
    );
}

/// E-70 review L3: two admins remove R at the same time and the removals arrive in two batches:
/// only the one that took R out is owed, so R gets one copy.
#[tokio::test]
async fn group_a_second_concurrent_removal_owes_nothing_more() {
    let directory = Directory::new();
    let (service, _state_lock, owner, contacts) = testing_service(&directory);
    let (removed, admin, other_admin) = (identity(2), identity(3), identity(7));
    let (group, path) = removal_rig(&service, &owner, &contacts).await;
    let op = |operation| run_op(&service, &owner, &contacts, Some(group), operation);
    let before = tips(&path, owner.id(), group);
    let (first, intake) = batch_of(&admin, group, &before, EventBody::Remove(removed.id()));
    let (second, other) = batch_of(
        &other_admin,
        group,
        &before,
        EventBody::Remove(removed.id()),
    );
    assert_eq!(op(intake).await.unwrap()["pass_on"], json!([removed.id()]));
    assert_eq!(op(other).await.unwrap()["pass_on"], json!([]));
    assert!(
        Group::open(&path, owner.id(), group)
            .unwrap()
            .resolution
            .accepted
            .contains(&second.id())
    );
    assert_eq!(
        owed_rows(&op(Operation::Owed).await.unwrap(), removed.id()),
        vec![hex::encode(first.id())]
    );
}

/// E-70 review L4: R itself sends the batch that holds its own removal (it got it from the admin
/// first): R holds the removal, so nothing is owed to it.
#[tokio::test]
async fn group_a_removal_from_the_removed_member_itself_is_not_owed_back() {
    let directory = Directory::new();
    let (service, _state_lock, owner, contacts) = testing_service(&directory);
    let (removed, admin) = (identity(2), identity(3));
    let (group, path) = removal_rig(&service, &owner, &contacts).await;
    let op = |operation| run_op(&service, &owner, &contacts, Some(group), operation);
    let (removal, _) = batch_of(
        &admin,
        group,
        &tips(&path, owner.id(), group),
        EventBody::Remove(removed.id()),
    );
    let taken = op(Operation::NetworkEvents {
        sender: removed.id(),
        events: vec![URL_SAFE_NO_PAD.encode(removal.wire())],
    })
    .await
    .unwrap();
    assert_eq!(taken["pass_on"], json!([]), "{taken}");
    let log = Group::open(&path, owner.id(), group).unwrap();
    assert!(log.resolution.accepted.contains(&removal.id()));
    assert!(!log.resolution.members.contains_key(&removed.id()));
    let owed = op(Operation::Owed).await.unwrap();
    assert_eq!(
        owed_rows(&owed, removed.id()),
        Vec::<String>::new(),
        "{owed}"
    );
}

#[tokio::test]
async fn group_a_parent_from_the_removed_member_completes_a_removal_owed_back() {
    let directory = Directory::new();
    let (service, _state_lock, owner, contacts) = testing_service(&directory);
    let (removed, admin) = (identity(2), identity(3));
    let (group, path) = removal_rig(&service, &owner, &contacts).await;
    let op = |operation| run_op(&service, &owner, &contacts, Some(group), operation);
    let (parent, _) = batch_of(
        &admin,
        group,
        &tips(&path, owner.id(), group),
        EventBody::Promote(removed.id()),
    );
    let (removal, intake) = batch_of(
        &admin,
        group,
        &[parent.id()],
        EventBody::Remove(removed.id()),
    );
    assert_eq!(op(intake).await.unwrap()["pass_on"], json!([]));
    let taken = op(Operation::NetworkEvents {
        sender: removed.id(),
        events: vec![URL_SAFE_NO_PAD.encode(parent.wire())],
    })
    .await
    .unwrap();
    assert_eq!(taken["pass_on"], json!([removed.id()]));
    assert_eq!(
        owed_rows(&op(Operation::Owed).await.unwrap(), removed.id()),
        vec![hex::encode(removal.id())]
    );
}

// D-81. M is the creator, R pins only M, and A is the removing admin.
enum ReturnCase {
    Readd,
    LaterChange,
    Conflict,
    Lagging,
    StillOut,
    Filters,
    Leave,
}

async fn return_exchange(case: ReturnCase) {
    let md = Directory::new();
    let (m, _lock, member, pins) = testing_service(&md);
    let (group, path) = removal_rig(&m, &member, &pins).await;
    let at_m = |op| run_op(&m, &member, &pins, Some(group), op);
    let rd = Directory::new();
    let owner = Arc::new(identity(2));
    let admin = identity(3);
    let mut r = Groups::new(&rd.0.join("control"), owner.id(), false).unwrap();
    let lock = Arc::new(std::fs::File::create(rd.0.join("control.lock")).unwrap());
    r.bind_state_lock(&lock);
    let contacts = Arc::new(RwLock::new(HashMap::from([(
        member.id(),
        member.public_key(),
    )])));
    let at_r = |op| run_op(&r, &owner, &contacts, Some(group), op);
    let initial = Group::open(&path, member.id(), group).unwrap();
    for page in export_order(&initial).chunks(3) {
        at_r(Operation::Ingest {
            sender: member.id(),
            events: page.iter().map(|event| hex::encode(event.wire())).collect(),
        })
        .await
        .unwrap();
    }
    let from_m = |events| Operation::NetworkEvents {
        sender: member.id(),
        events,
    };
    let have = |sender, summary, answer| Operation::NetworkHave {
        sender,
        summary,
        answer,
    };
    let summary = |value: &Value| serde_json::from_value::<Payload>(value["have"].clone()).unwrap();
    let before = tips(&path, member.id(), group);
    let (removal, intake) = batch_of(&admin, group, &before, EventBody::Remove(owner.id()));
    let old = initial.summary(group);
    let shown = at_r(Operation::Show { start: 0 }).await.unwrap();
    assert_eq!(shown["owner_added_back"], false);
    if matches!(case, ReturnCase::Leave) {
        at_r(Operation::Write(EventBody::Leave)).await.unwrap();
        assert_eq!(
            at_r(have(member.id(), old, true)).await.unwrap()["drop"],
            "non_member"
        );
        assert!(!r.may_announce(group, owner.id(), member.id()));
        return;
    }
    let wire = URL_SAFE_NO_PAD.encode(removal.wire());
    at_r(from_m(vec![wire.clone()])).await.unwrap();
    assert!(!r.may_announce(group, owner.id(), member.id()));
    assert_eq!(
        at_r(Operation::Summary { peer: member.id() })
            .await
            .unwrap()["drop"],
        "non_member"
    );
    let answer = at_r(have(member.id(), old.clone(), true)).await.unwrap();
    assert_eq!(answer["events"], json!([wire]));
    match case {
        ReturnCase::Filters => {
            contacts
                .write()
                .unwrap()
                .insert(identity(8).id(), identity(8).public_key());
            for peer in [admin.id(), identity(8).id()] {
                for answer in [false, true] {
                    assert_eq!(
                        at_r(have(peer, old.clone(), answer)).await.unwrap()["drop"],
                        "non_member"
                    );
                }
            }
            let blocked = r
                .request(
                    owner.clone(),
                    contacts.clone(),
                    Some(group),
                    have(member.id(), old.clone(), true),
                    |_| true,
                    |_, _| {},
                )
                .await
                .unwrap();
            assert_eq!(blocked["drop"], "blocked");
            r.forget(owner.id(), group, || Ok(())).await.unwrap();
            assert_eq!(
                at_r(have(member.id(), old, true)).await.unwrap()["drop"],
                "unknown_group"
            );
            return;
        }
        ReturnCase::Lagging => {
            at_m(Operation::NetworkEvents {
                sender: owner.id(),
                events: serde_json::from_value(answer["events"].clone()).unwrap(),
            })
            .await
            .unwrap();
            assert!(!m.may_announce(group, member.id(), owner.id()));
            return;
        }
        _ => {}
    }
    at_m(intake).await.unwrap();
    assert!(!m.may_announce(group, member.id(), owner.id()));
    if matches!(case, ReturnCase::StillOut) {
        at_m(Operation::Write(EventBody::Demote(admin.id())))
            .await
            .unwrap();
        let crafted = Group::open(&path, member.id(), group)
            .unwrap()
            .summary(group);
        let reply = at_r(have(member.id(), crafted, true)).await.unwrap();
        let limited = at_m(have(owner.id(), summary(&reply), true)).await.unwrap();
        assert_eq!(limited["events"], json!([]));
        assert!(limited["have"].is_null());
        assert!(!r.may_announce(group, owner.id(), member.id()));
        return;
    }
    let readd = matches!(case, ReturnCase::Readd | ReturnCase::LaterChange);
    let (event, intake) = if readd {
        batch_of(&admin, group, &[removal.id()], add_back(&owner))
    } else {
        batch_of(&member, group, &before, EventBody::Remove(admin.id()))
    };
    assert_eq!(at_m(intake).await.unwrap()["returned"], json!([owner.id()]));
    let offer = summary(&at_m(Operation::Summary { peer: owner.id() }).await.unwrap());
    assert_eq!(
        at_r(have(member.id(), offer.clone(), false)).await.unwrap()["equal"],
        false
    );
    let reply = at_r(have(member.id(), offer, true)).await.unwrap();
    let page = at_m(have(owner.id(), summary(&reply), true)).await.unwrap();
    let events: Vec<String> = serde_json::from_value(page["events"].clone()).unwrap();
    assert!(events.contains(&URL_SAFE_NO_PAD.encode(event.wire())));
    let mut forged = event.wire().to_vec();
    *forged.last_mut().unwrap() ^= 1;
    let rejected = at_r(from_m(vec![URL_SAFE_NO_PAD.encode(forged)]))
        .await
        .unwrap();
    assert_eq!(rejected["drops"], json!(["bad_signature"]));
    assert!(!r.may_announce(group, owner.id(), member.id()));
    at_r(from_m(events)).await.unwrap();
    assert!(r.may_announce(group, owner.id(), member.id()));
    assert_eq!(
        at_r(Operation::Show { start: 0 }).await.unwrap()["owner_added_back"],
        readd
    );
    if matches!(case, ReturnCase::LaterChange) {
        let (promotion, _) = batch_of(&admin, group, &[event.id()], EventBody::Promote(owner.id()));
        at_r(from_m(vec![URL_SAFE_NO_PAD.encode(promotion.wire())]))
            .await
            .unwrap();
        let shown = at_r(Operation::Show { start: 0 }).await.unwrap();
        assert_eq!(shown["owner_is_member"], true);
        assert_eq!(shown["owner_added_back"], false);
        return;
    }
    at_r(Operation::Write(EventBody::Leave)).await.unwrap();
    assert_eq!(
        at_r(have(member.id(), old, true)).await.unwrap()["drop"],
        "non_member"
    );
    if readd {
        // A fresh add after a voluntary exit is an ordinary join.
        let parents = tips(
            &r.directory.join(format!("{group}.json")),
            owner.id(),
            group,
        );
        let (join, _) = batch_of(&admin, group, &parents, add_back(&owner));
        at_r(from_m(vec![URL_SAFE_NO_PAD.encode(join.wire())]))
            .await
            .unwrap();
        let shown = at_r(Operation::Show { start: 0 }).await.unwrap();
        assert_eq!(shown["owner_is_member"], true);
        assert_eq!(shown["owner_added_back"], false);
    }
}

fn add_back(owner: &Identity) -> EventBody {
    EventBody::Add {
        identity: owner.public_key(),
        replaces: None,
        label: "again".into(),
    }
}

#[tokio::test]
async fn group_a_removed_member_takes_its_readd_from_a_member_contact() {
    return_exchange(ReturnCase::Readd).await;
}
#[tokio::test]
async fn group_return_notice_expires_on_a_later_role_change() {
    return_exchange(ReturnCase::LaterChange).await;
}
#[tokio::test]
async fn group_a_removed_member_takes_a_lost_conflict_from_a_member_contact() {
    return_exchange(ReturnCase::Conflict).await;
}
#[tokio::test]
async fn group_a_removed_member_drops_summaries_it_should() {
    return_exchange(ReturnCase::Filters).await;
    return_exchange(ReturnCase::Leave).await;
}
#[tokio::test]
async fn group_a_member_counting_r_out_answers_only_the_removal() {
    return_exchange(ReturnCase::StillOut).await;
}
#[tokio::test]
async fn group_a_lagging_member_learns_the_removal_from_r() {
    return_exchange(ReturnCase::Lagging).await;
}

#[tokio::test]
async fn group_a_return_intake_announces_once() {
    for (pinned, again) in [(true, false), (true, true), (false, false)] {
        let directory = Directory::new();
        let (service, _lock, owner, contacts) = testing_service(&directory);
        let (group, path) = removal_rig(&service, &owner, &contacts).await;
        let op = |operation| run_op(&service, &owner, &contacts, Some(group), operation);
        let (r, a) = (identity(2), identity(3));
        let (remove, batch) = batch_of(
            &a,
            group,
            &tips(&path, owner.id(), group),
            EventBody::Remove(r.id()),
        );
        op(batch).await.unwrap();
        if !pinned {
            contacts.write().unwrap().clear();
        }
        let (add, _) = batch_of(&a, group, &[remove.id()], add_back(&r));
        let mut events = vec![URL_SAFE_NO_PAD.encode(add.wire())];
        if again {
            let (second, _) = batch_of(&a, group, &[add.id()], EventBody::Remove(r.id()));
            events.push(URL_SAFE_NO_PAD.encode(second.wire()));
        }
        let intake = || Operation::NetworkEvents {
            sender: a.id(),
            events: events.clone(),
        };
        let expected = if pinned && !again {
            json!([r.id()])
        } else {
            json!([])
        };
        assert_eq!(op(intake()).await.unwrap()["returned"], expected);
        assert_eq!(op(intake()).await.unwrap()["returned"], json!([]));
    }
}
