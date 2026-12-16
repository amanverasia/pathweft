//! E-7 part 2c, step 5: the owner repair import (`group repair-import`) at the group layer.
//! Each test runs two or more independent group stores (one per node) and moves signed event
//! copies between them by hand, as an owner would with `group export` and `group repair-import`.

use super::*;
use pathweft_core::group::MAX_EVENT_WIRE;

fn identity(seed: u8) -> Identity {
    Identity::from_seed([seed; 32]).unwrap()
}

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("pw-repair-{}", Uuid::new_v4()));
        storage::private_directory(&path).unwrap();
        Self(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type Contacts = Arc<RwLock<HashMap<NodeId, PublicKey>>>;

/// One node's group store: its folder, its owner and its pinned contacts.
struct Side {
    control: PathBuf,
    service: Groups,
    owner: Arc<Identity>,
    contacts: Contacts,
    lock: Arc<std::fs::File>,
}

impl Side {
    fn new(dir: &Dir, name: &str, seed: u8, contacts: &[&Identity]) -> Self {
        let control = dir.0.join(name);
        let lock = Arc::new(std::fs::File::create(dir.0.join(format!("{name}.lock"))).unwrap());
        let owner = Arc::new(identity(seed));
        let mut service = Groups::new(&control, owner.id(), false).unwrap();
        service.bind_state_lock(&lock);
        Self {
            control,
            service,
            owner,
            contacts: Arc::new(RwLock::new(
                contacts
                    .iter()
                    .map(|other| (other.id(), other.public_key()))
                    .collect(),
            )),
            lock,
        }
    }

    /// A restart: a new service over the same folder.
    fn restart(&mut self) {
        let mut service = Groups::new(&self.control, self.owner.id(), false).unwrap();
        service.bind_state_lock(&self.lock);
        self.service = service;
    }

    async fn call(&self, group: Option<NodeId>, operation: Operation) -> Result<Value> {
        self.service
            .request(
                Arc::clone(&self.owner),
                Arc::clone(&self.contacts),
                group,
                operation,
                |_| false,
                |_, _| {},
            )
            .await
    }

    async fn create(&self) -> NodeId {
        let value = self
            .call(
                None,
                Operation::Create {
                    name: "Repair".into(),
                    channel: "example.team".parse().unwrap(),
                },
            )
            .await
            .unwrap();
        serde_json::from_value(value["group"].clone()).unwrap()
    }

    async fn write(&self, group: NodeId, body: EventBody) -> String {
        let value = self
            .call(Some(group), Operation::Write(body))
            .await
            .unwrap();
        value["event"].as_str().unwrap().to_owned()
    }

    async fn export(&self, group: NodeId) -> Vec<String> {
        let value = self
            .call(Some(group), Operation::Export { start: 0 })
            .await
            .unwrap();
        serde_json::from_value(value["events"].clone()).unwrap()
    }

    /// Send the copies to a new node as ordinary owner ingest: it starts the group file there.
    async fn seed(&self, from: &Side, group: NodeId) {
        for chunk in from.export(group).await.chunks(3) {
            self.call(
                Some(group),
                Operation::Ingest {
                    sender: from.owner.id(),
                    events: chunk.to_vec(),
                },
            )
            .await
            .unwrap();
        }
    }

    async fn repair(&self, group: NodeId, events: &[String]) -> Result<Value> {
        self.call(
            Some(group),
            Operation::RepairImport {
                events: events.to_vec(),
            },
        )
        .await
    }

    /// Import copies in batches of three, parents first. Returns every verdict.
    async fn repair_all(&self, group: NodeId, events: &[String]) -> Vec<Value> {
        let mut verdicts = Vec::new();
        for chunk in events.chunks(3) {
            let reply = self.repair(group, chunk).await.unwrap();
            verdicts.extend(reply["verdicts"].as_array().unwrap().iter().cloned());
        }
        verdicts
    }

    async fn show(&self, group: NodeId) -> Value {
        let mut rows = Vec::new();
        let mut start = 0;
        loop {
            let mut page = self
                .call(Some(group), Operation::Show { start })
                .await
                .unwrap();
            rows.append(page["reports"].as_array_mut().unwrap());
            match page["next_start"].as_u64() {
                Some(next) => start = usize::try_from(next).unwrap(),
                None => {
                    page["reports"] = json!(rows);
                    return page;
                }
            }
        }
    }

    fn file_names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.service.directory)
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn group_file(&self, group: NodeId) -> PathBuf {
        self.service.directory.join(format!("{group}.json"))
    }
}

fn verdict_names(verdicts: &[Value]) -> Vec<(String, Option<String>)> {
    verdicts
        .iter()
        .map(|row| {
            (
                row["verdict"].as_str().unwrap().to_owned(),
                row["reason"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

fn member_ids(show: &Value) -> Vec<String> {
    show["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["member"].as_str().unwrap().to_owned())
        .collect()
}

/// Two admins, a (the creator) and b, who each hold a copy of the history up to b's promotion.
async fn two_admins(dir: &Dir) -> (Side, Side, NodeId) {
    let (a, b) = (identity(1), identity(2));
    let side_a = Side::new(dir, "a", 1, &[&b]);
    let side_b = Side::new(dir, "b", 2, &[&a]);
    let group = side_a.create().await;
    side_a
        .write(
            group,
            EventBody::Add {
                identity: b.public_key(),
                replaces: None,
                label: "b".into(),
            },
        )
        .await;
    side_a.write(group, EventBody::Promote(b.id())).await;
    side_b.seed(&side_a, group).await;
    (side_a, side_b, group)
}

fn without(events: &[String], known: &[String]) -> Vec<String> {
    events
        .iter()
        .filter(|event| !known.contains(event))
        .cloned()
        .collect()
}

#[tokio::test]
async fn repair_import_settles_a_mutual_removal_from_retained_history() {
    let dir = Dir::new();
    let (a, b, group) = two_admins(&dir).await;
    let (a_id, b_id) = (a.owner.id(), b.owner.id());
    let shared = a.export(group).await;
    // Each admin removes the other while apart, so neither holds the other's removal.
    a.write(group, EventBody::Remove(b_id)).await;
    b.write(group, EventBody::Remove(a_id)).await;
    assert_eq!(member_ids(&a.show(group).await), [a_id.to_string()]);
    assert_eq!(member_ids(&b.show(group).await), [b_id.to_string()]);
    let (a_log, b_log) = (a.export(group).await, b.export(group).await);
    assert_ne!(a_log, b_log);
    let files = (a.file_names(), b.file_names());

    // The owners exchange the copies they hold. The signed create is skipped: both have it.
    let for_b = without(&a_log, &shared);
    let for_a = without(&b_log, &shared);
    assert_eq!(for_b.len(), 1);
    let verdicts_b = b.repair_all(group, &for_b).await;
    let verdicts_a = a.repair_all(group, &for_a).await;
    assert_eq!(verdict_names(&verdicts_b).len(), 1);
    assert_eq!(verdict_names(&verdicts_a).len(), 1);

    // Both now hold the same signed history and agree on who is still a member.
    let (a_show, b_show) = (a.show(group).await, b.show(group).await);
    assert_eq!(a.export(group).await.len(), 5);
    assert_eq!(
        a.export(group).await.into_iter().collect::<BTreeSet<_>>(),
        b.export(group).await.into_iter().collect::<BTreeSet<_>>()
    );
    assert_eq!(member_ids(&a_show), member_ids(&b_show));
    assert_eq!(member_ids(&a_show).len(), 1);
    // `group show` marks the senior removal and shows which events the rules accepted.
    let conflict_rows = |show: &Value| -> Vec<Value> {
        show["reports"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["report"] == "conflict" && row["kind"] == "mutual_removal")
            .cloned()
            .collect()
    };
    for show in [&a_show, &b_show] {
        let rows = conflict_rows(show);
        assert_eq!(rows.len(), 2, "{show}");
        assert_eq!(rows.iter().filter(|row| row["senior"] == true).count(), 1);
        for row in &rows {
            assert_eq!(row["accepted"], row["senior"], "{row}");
        }
    }
    assert_eq!(conflict_rows(&a_show), conflict_rows(&b_show));
    // No new group file on either node, and no gap.
    assert_eq!((a.file_names(), b.file_names()), files);
    assert_eq!(a_show["counts"]["waiting"], 0);
    assert_eq!(a_show["counts"]["missing"], 0);
    // The original signed bytes are what is saved.
    for (side, log) in [(&a, &a_log), (&b, &b_log)] {
        let saved = side.export(group).await;
        for event in log {
            assert!(saved.contains(event));
        }
    }
}

#[tokio::test]
async fn repair_import_with_a_missing_ancestor_waits_and_counts_each_missing_id_once() {
    let dir = Dir::new();
    let (a, b, group) = two_admins(&dir).await;
    // b writes two events in a row: the second cites the first, which a does not hold.
    let add = |seed: u8| EventBody::Add {
        identity: identity(seed).public_key(),
        replaces: None,
        label: String::new(),
    };
    let first = b.write(group, add(3)).await;
    let second = b.write(group, add(4)).await;
    let log = b.export(group).await;
    let wire = |id: &str| -> String {
        log.iter()
            .find(|hex| hex::encode(Event::decode(&hex::decode(hex).unwrap()).unwrap().id()) == id)
            .unwrap()
            .clone()
    };
    let before = std::fs::read(a.group_file(group)).unwrap();
    // The child alone: it waits, claims no ID and is reported with exactly one missing ID.
    let reply = a.repair(group, &[wire(&second)]).await.unwrap();
    assert_eq!(
        verdict_names(reply["verdicts"].as_array().unwrap()),
        [("buffered".into(), Some("missing_ancestor".into()))]
    );
    assert_eq!(
        (reply["waiting"].clone(), reply["missing"].clone()),
        (json!(1), json!(1))
    );
    let show = a.show(group).await;
    assert_eq!(show["counts"]["waiting"], 1);
    assert_eq!(show["counts"]["missing"], 1);
    let gaps: Vec<_> = show["reports"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["report"] == "log_gap")
        .map(|row| row["missing"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(gaps, std::slice::from_ref(&first));
    // A waiting copy claims no event ID: the export lists no copy of the waiting event.
    assert!(!a.export(group).await.contains(&wire(&second)));
    assert_ne!(std::fs::read(a.group_file(group)).unwrap(), before);
    // The gap survives a restart, and the parent then settles both copies.
    let mut a = a;
    a.restart();
    let show = a.show(group).await;
    assert_eq!(
        (
            show["counts"]["waiting"].clone(),
            show["counts"]["missing"].clone()
        ),
        (json!(1), json!(1))
    );
    let reply = a.repair(group, &[wire(&first)]).await.unwrap();
    assert_eq!(reply["verdicts"][0]["verdict"], "accepted");
    assert_eq!(
        (reply["waiting"].clone(), reply["missing"].clone()),
        (json!(0), json!(0))
    );
    assert!(a.export(group).await.contains(&wire(&second)));
}

#[tokio::test]
async fn two_waiting_copies_naming_one_missing_parent_count_one_missing_id() {
    let dir = Dir::new();
    let (a, b, group) = two_admins(&dir).await;
    let b_id = b.owner.id();
    let missing: EventId = Sha256::digest(b"never held").into();
    let sign = |body| Event::sign(&identity(2), *group.as_bytes(), &[missing], body).unwrap();
    let copies: Vec<String> = [EventBody::Demote(b_id), EventBody::Promote(b_id)]
        .into_iter()
        .map(|body| hex::encode(sign(body).wire()))
        .collect();
    let reply = a.repair(group, &copies).await.unwrap();
    assert_eq!(reply["waiting"], 2);
    assert_eq!(reply["missing"], 1);
    let show = a.show(group).await;
    assert_eq!(show["counts"]["missing"], 1);
    assert_eq!(
        show["reports"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["report"] == "log_gap")
            .count(),
        1
    );
}

#[tokio::test]
async fn when_both_removals_are_gone_nothing_is_invented_and_nothing_bypasses_the_rules() {
    let dir = Dir::new();
    let (a, b, group) = two_admins(&dir).await;
    let (a_id, b_id) = (a.owner.id(), b.owner.id());
    // a removes b. b's removal of a is lost everywhere: b never saved it, a never saw it.
    let removal = a.write(group, EventBody::Remove(b_id)).await;
    let a_log = a.export(group).await;
    let files = a.file_names();
    let before = a.show(group).await;
    assert_eq!(member_ids(&before), [a_id.to_string()]);
    // b's signed events that do exist are repaired in, and change nothing about b's removal.
    let shared = b.export(group).await;
    let verdicts = a.repair_all(group, &shared).await;
    assert!(
        verdict_names(&verdicts)
            .iter()
            .all(|(verdict, _)| verdict == "duplicate")
    );
    let after = a.show(group).await;
    // A zero gap count does not prove the history is complete: nothing cites the lost removal.
    assert_eq!(after["counts"]["missing"], 0);
    assert!(
        after["reports"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["report"] != "log_gap" && row["report"] != "conflict")
    );
    assert_eq!(member_ids(&after), member_ids(&before));
    assert_eq!(a.export(group).await, a_log);
    assert_eq!(a.file_names(), files);
    // A removal of a written later by someone who is not an admin is not accepted, and a fresh
    // signature cannot stand in for the lost event: b is out, so b's new removal is judged by
    // the rules and is refused.
    let mut parent = [0_u8; 32];
    hex::decode_to_slice(&removal, &mut parent).unwrap();
    let late = Event::sign(
        &identity(2),
        *group.as_bytes(),
        &[parent],
        EventBody::Remove(a_id),
    )
    .unwrap();
    let reply = a.repair(group, &[hex::encode(late.wire())]).await.unwrap();
    let verdict = &reply["verdicts"][0];
    assert_ne!(verdict["verdict"], "accepted", "{verdict}");
    assert_eq!(member_ids(&a.show(group).await), [a_id.to_string()]);
}

#[tokio::test]
async fn repair_import_refuses_what_it_should() {
    let dir = Dir::new();
    let (a, b, group) = two_admins(&dir).await;
    let log = a.export(group).await;
    let path = a.group_file(group);
    let before = std::fs::read(&path).unwrap();
    let files = a.file_names();

    // An unknown group is an error before any lock or file, and no file is created.
    let stranger: NodeId = hex::encode([9_u8; 32]).parse().unwrap();
    let error = a.repair(stranger, &log[..1]).await.unwrap_err();
    assert_eq!(error.to_string(), "unknown group");
    assert_eq!(a.file_names(), files);
    // A group that the node holds only as an unreadable or half-formed file is not repaired
    // into: here the file has no accepted create event.
    let orphan_group: NodeId = hex::encode([7_u8; 32]).parse().unwrap();
    let mut empty = Group::default();
    let parent: EventId = Sha256::digest(b"parent").into();
    let orphan = Event::sign(
        &identity(2),
        *orphan_group.as_bytes(),
        &[parent],
        EventBody::Leave,
    )
    .unwrap();
    empty.buffer(Waiting {
        event: orphan,
        arrival: 1,
        sender: a.owner.id(),
        time: WaitingTime {
            epoch: None,
            received: 0,
            age_at_receive: 0,
        },
    });
    let orphan_path = a.group_file(orphan_group);
    empty
        .save(&orphan_path, a.owner.id(), orphan_group)
        .unwrap();
    a.service.held.lock().unwrap().insert(orphan_group);
    let orphan_before = std::fs::read(&orphan_path).unwrap();
    let files = a.file_names();
    let error = a.repair(orphan_group, &log[..1]).await.unwrap_err();
    assert!(error.to_string().contains("no accepted create"), "{error}");
    assert_eq!(std::fs::read(&orphan_path).unwrap(), orphan_before);

    // Request errors: no copy, and too many copies.
    for events in [vec![], vec![log[0].clone(); 4]] {
        let error = a.repair(group, &events).await.unwrap_err().to_string();
        assert!(error.contains("one to three"), "{error}");
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);

    // Per-copy verdicts: a bad signature, a wrong group and an oversize copy.
    let b_id = b.owner.id();
    let genuine = b.write(group, EventBody::Demote(b_id)).await;
    let wire = b
        .export(group)
        .await
        .into_iter()
        .find(|hex| hex::encode(Event::decode(&hex::decode(hex).unwrap()).unwrap().id()) == genuine)
        .unwrap();
    let mut forged = hex::decode(&wire).unwrap();
    let last = forged.len() - 1;
    forged[last] ^= 1;
    let elsewhere = hex::encode(
        Event::sign(
            &identity(2),
            [5; 32],
            &[*group.as_bytes()],
            EventBody::Leave,
        )
        .unwrap()
        .wire(),
    );
    let oversize = hex::encode(vec![0_u8; MAX_EVENT_WIRE + 1]);
    let reply = a
        .repair(group, &[hex::encode(forged), elsewhere, oversize])
        .await
        .unwrap();
    assert_eq!(
        verdict_names(reply["verdicts"].as_array().unwrap()),
        [
            ("invalid".into(), Some("bad_signature".into())),
            ("invalid".into(), Some("wrong_group".into())),
            ("malformed".into(), Some("oversize".into())),
        ]
    );
    // Text that is not hexadecimal is one malformed copy, not a request error: it is reported
    // and charged, and the genuine copy beside it is still handled. No event was claimed by the
    // forged copy above, so the genuine one is accepted.
    let reply = a
        .repair(group, &["not hex".to_owned(), wire])
        .await
        .unwrap();
    assert_eq!(
        verdict_names(reply["verdicts"].as_array().unwrap()),
        [
            ("malformed".into(), Some("bad_base64".into())),
            ("accepted".into(), None),
        ]
    );
    assert_eq!(a.file_names(), files);
}

#[tokio::test]
async fn repair_import_is_charged_to_the_owner_and_the_charge_survives_a_restart() {
    let dir = Dir::new();
    let (mut a, _b, group) = two_admins(&dir).await;
    let log = a.export(group).await;
    // 64 batches an hour, like any supplier. Held copies are cheap, so the limit is reached.
    for _ in 0..BATCH_LIMIT {
        a.repair(group, &log[..1]).await.unwrap();
    }
    let error = a.repair(group, &log[..1]).await.unwrap_err();
    assert!(error.to_string().contains("rate exceeded"), "{error}");
    a.restart();
    let error = a.repair(group, &log[..1]).await.unwrap_err();
    assert!(error.to_string().contains("rate exceeded"), "{error}");
    // The other suppliers' rows are separate: a pinned contact's own allowance is untouched.
    let contact = identity(2).id();
    let reply = a
        .call(
            Some(group),
            Operation::Ingest {
                sender: contact,
                events: log[..1].to_vec(),
            },
        )
        .await
        .unwrap();
    assert_eq!(reply["verdicts"][0]["verdict"], "duplicate");

    // Twenty malformed copies pause the owner for an hour, in this group only.
    let dir = Dir::new();
    let (mut a, _b, group) = two_admins(&dir).await;
    let junk = hex::encode([1_u8, 2, 3]);
    for _ in 0..6 {
        a.repair(group, &vec![junk.clone(); 3]).await.unwrap();
    }
    let reply = a.repair(group, &vec![junk.clone(); 3]).await.unwrap();
    let verdicts = verdict_names(reply["verdicts"].as_array().unwrap());
    assert_eq!(verdicts[0].0, "malformed");
    assert_eq!(verdicts[1].0, "malformed");
    assert_eq!(
        verdicts[2],
        ("refused".into(), Some("contact_ignored".into()))
    );
    a.restart();
    let error = a.repair(group, &[junk]).await.unwrap_err();
    assert!(error.to_string().contains("ignored"), "{error}");
}

#[tokio::test]
async fn waiting_copies_of_the_owner_stay_inside_the_per_supplier_bound() {
    let dir = Dir::new();
    let (a, _b, group) = two_admins(&dir).await;
    let copies: Vec<String> = (0..20_usize)
        .map(|index| {
            let parent: EventId = Sha256::digest(index.to_be_bytes()).into();
            hex::encode(
                Event::sign(&identity(2), *group.as_bytes(), &[parent], EventBody::Leave)
                    .unwrap()
                    .wire(),
            )
        })
        .collect();
    let mut last = json!(null);
    for chunk in copies.chunks(3) {
        last = a.repair(group, chunk).await.unwrap();
    }
    assert_eq!(last["waiting"], MAX_WAITING_PER_CONTACT);
    assert!(last["missing"].as_u64().unwrap() <= MAX_WAITING_PER_CONTACT as u64);
    let show = a.show(group).await;
    assert_eq!(show["counts"]["waiting"], MAX_WAITING_PER_CONTACT);
}

#[tokio::test]
async fn an_owner_who_left_can_still_repair_the_retained_log() {
    let dir = Dir::new();
    let (a, b, group) = two_admins(&dir).await;
    let a_id = a.owner.id();
    // b becomes the only other admin and removes a while a is offline.
    let removal = b.write(group, EventBody::Remove(a_id)).await;
    let wire = b
        .export(group)
        .await
        .into_iter()
        .find(|hex| hex::encode(Event::decode(&hex::decode(hex).unwrap()).unwrap().id()) == removal)
        .unwrap();
    let reply = a.repair(group, &[wire]).await.unwrap();
    assert_eq!(reply["verdicts"][0]["verdict"], "accepted");
    let show = a.show(group).await;
    assert_eq!(show["owner_is_member"], false);
    // The removed owner may still repair: the retained log is readable and its create accepted.
    let reply = a.repair(group, &b.export(group).await[..1]).await.unwrap();
    assert_eq!(reply["verdicts"][0]["verdict"], "duplicate");
}

/// The saved rate history holds one row per contact at most, and a file with more is refused.
/// With every contact row still active, the owner's repair cannot add a 257th row, and the group
/// stays readable. A bad summary from a sender with no free row is not recorded either.
#[tokio::test]
async fn the_owner_repair_cannot_add_a_rate_row_beyond_the_contact_cap() {
    let dir = Dir::new();
    let contacts: Vec<Identity> = (0..crate::node::MAX_CONTACTS)
        .map(|index| {
            let mut seed = [0xAA; 32];
            seed[..2].copy_from_slice(&u16::try_from(index).unwrap().to_be_bytes());
            Identity::from_seed(seed).unwrap()
        })
        .collect();
    let refs: Vec<&Identity> = contacts.iter().collect();
    let a = Side::new(&dir, "a", 1, &refs);
    let group = a.create().await;
    let create = a.export(group).await.remove(0);
    for contact in &contacts {
        a.call(
            Some(group),
            Operation::Ingest {
                sender: contact.id(),
                events: vec![create.clone()],
            },
        )
        .await
        .unwrap();
    }
    let file_path = a.group_file(group);
    let saved = || -> usize {
        let file: GroupFile = storage::read_private_json(&file_path, STATE_BYTES)
            .unwrap()
            .unwrap();
        file.rates.len()
    };
    assert_eq!(saved(), crate::node::MAX_CONTACTS);
    let error = a
        .repair(group, std::slice::from_ref(&create))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("too many senders"), "{error}");
    assert_eq!(saved(), crate::node::MAX_CONTACTS);
    // The file is still readable, after a restart too.
    let mut a = a;
    a.restart();
    a.show(group).await;
    assert_eq!(saved(), crate::node::MAX_CONTACTS);
    // A group with free rows takes the owner's repair as usual.
    let other = a.create().await;
    let create = a.export(other).await.remove(0);
    a.repair(other, &[create]).await.unwrap();
}

/// `show` and `export` drop waiting copies that outlived the seven-day bound and save the file.
/// The counters the node status reads follow that save.
#[tokio::test]
async fn show_and_export_refresh_the_status_counters_after_an_expiry() {
    for through_export in [false, true] {
        let dir = Dir::new();
        let mut a = Side::new(&dir, "a", 1, &[]);
        let group = a.create().await;
        let parent: EventId = Sha256::digest(b"gone").into();
        let orphan =
            Event::sign(&identity(2), *group.as_bytes(), &[parent], EventBody::Leave).unwrap();
        // A copy received at the start of time: long past the waiting bound by any clock.
        let path = a.group_file(group);
        let mut log = Group::open(&path, a.owner.id(), group).unwrap();
        log.buffer(Waiting {
            event: orphan,
            arrival: 1_000,
            sender: a.owner.id(),
            time: WaitingTime {
                epoch: None,
                received: 0,
                age_at_receive: 0,
            },
        });
        log.save(&path, a.owner.id(), group).unwrap();
        a.restart();
        assert_eq!(a.service.warm(a.owner.id()).await.unwrap(), 1);
        let status = |a: &Side| {
            a.service.network_status(
                a.owner.id(),
                &a.contacts.read().unwrap(),
                &ExchangeView::default(),
            )
        };
        let network = status(&a);
        assert_eq!(
            (network["waiting"].clone(), network["missing"].clone()),
            (json!(1), json!(1))
        );
        if through_export {
            a.export(group).await;
        } else {
            a.show(group).await;
        }
        let network = status(&a);
        assert_eq!(network["waiting"], 0, "{network}");
        assert_eq!(network["missing"], 0, "{network}");
        // The membership memory was not emptied by the refresh.
        assert_eq!(network["groups_checked"], 1);
        let app = a
            .service
            .known
            .lock()
            .unwrap()
            .get(&group)
            .map(|known| known.members.contains(&a.owner.id()));
        assert_eq!(app, Some(true), "export={through_export}");
    }
}

/// The other side of the cap (step 5 review): the owner's repair row holds a slot, and the last
/// contact without a row still gets one, because the owner's row gives way. Every contact keeps
/// its D-26 place. With all 256 contact rows active, the owner's next repair is the one refused.
#[tokio::test]
async fn the_owner_repair_row_gives_way_to_the_last_contact() {
    let dir = Dir::new();
    let contacts: Vec<Identity> = (0..crate::node::MAX_CONTACTS)
        .map(|index| {
            let mut seed = [0xAB; 32];
            seed[..2].copy_from_slice(&u16::try_from(index).unwrap().to_be_bytes());
            Identity::from_seed(seed).unwrap()
        })
        .collect();
    let refs: Vec<&Identity> = contacts.iter().collect();
    let a = Side::new(&dir, "a", 1, &refs);
    let group = a.create().await;
    let create = a.export(group).await.remove(0);
    let last = contacts.last().unwrap();
    a.write(
        group,
        EventBody::Add {
            identity: last.public_key(),
            replaces: None,
            label: String::new(),
        },
    )
    .await;
    a.repair(group, std::slice::from_ref(&create))
        .await
        .unwrap();
    for contact in &contacts[..contacts.len() - 1] {
        a.call(
            Some(group),
            Operation::Ingest {
                sender: contact.id(),
                events: vec![create.clone()],
            },
        )
        .await
        .unwrap();
    }
    let path = a.group_file(group);
    let saved = || -> usize {
        let file: GroupFile = storage::read_private_json(&path, STATE_BYTES)
            .unwrap()
            .unwrap();
        file.rates.len()
    };
    assert_eq!(saved(), crate::node::MAX_CONTACTS);
    let owner = a.owner.id();
    let has_row = |id: NodeId| -> bool {
        let file: GroupFile = storage::read_private_json(&path, STATE_BYTES)
            .unwrap()
            .unwrap();
        file.rates.contains_key(&id)
    };
    assert!(has_row(owner));
    // Over the network the last contact is taken, not dropped, and the owner's row gives way.
    let taken = a
        .call(
            Some(group),
            Operation::NetworkEvents {
                sender: last.id(),
                events: vec![URL_SAFE_NO_PAD.encode(hex::decode(&create).unwrap())],
            },
        )
        .await
        .unwrap();
    assert_ne!(taken, json!({"drop": "rate_limit"}));
    assert_eq!(saved(), crate::node::MAX_CONTACTS);
    assert!(has_row(last.id()));
    assert!(!has_row(owner));
    // Every row is now an active contact: the owner's repair is refused and nothing is saved.
    let before = std::fs::read(&path).unwrap();
    let error = a
        .repair(group, std::slice::from_ref(&create))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("too many senders"), "{error}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(saved(), crate::node::MAX_CONTACTS);
}
