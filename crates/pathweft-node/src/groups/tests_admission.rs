//! E-7 part 2c, steps 1 and 2: group-file admission, the private store, the public-relay refusal
//! and the owner's key decisions.

use super::admission::{
    ClosedInvitation, MAX_CLOSED_INVITATIONS_PER_CONTACT, MAX_GROUP_FILES, MAX_GROUP_INVITATIONS,
    store_path,
};
use super::*;
use pathweft_core::group::Role;

fn identity(seed: u8) -> Identity {
    Identity::from_seed([seed; 32]).unwrap()
}

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("pw-adm-{}", Uuid::new_v4()));
        storage::private_directory(&path).unwrap();
        Self(path)
    }

    fn control(&self) -> PathBuf {
        self.0.join("control")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type Contacts = Arc<RwLock<HashMap<NodeId, PublicKey>>>;
type Events = Arc<Mutex<Vec<(String, Value)>>>;

struct Rig {
    service: Groups,
    owner: Arc<Identity>,
    contacts: Contacts,
    events: Events,
    _lock: Arc<std::fs::File>,
}

fn rig_with(dir: &Dir, public_relay: bool) -> Rig {
    let lock = Arc::new(std::fs::File::create(dir.0.join("control.lock")).unwrap());
    let owner = Arc::new(identity(1));
    let mut service = Groups::new(&dir.control(), owner.id(), public_relay).unwrap();
    service.bind_state_lock(&lock);
    let member = identity(2);
    Rig {
        service,
        owner,
        contacts: Arc::new(RwLock::new(HashMap::from([(
            member.id(),
            member.public_key(),
        )]))),
        events: Events::default(),
        _lock: lock,
    }
}

fn rig(dir: &Dir) -> Rig {
    rig_with(dir, false)
}

impl Rig {
    async fn call_with(
        &self,
        group: Option<NodeId>,
        operation: Operation,
        blocked: impl Fn(&NodeId) -> bool,
    ) -> Result<Value> {
        let sink = Arc::clone(&self.events);
        self.service
            .request(
                Arc::clone(&self.owner),
                Arc::clone(&self.contacts),
                group,
                operation,
                blocked,
                move |event, row| sink.lock().unwrap().push((event.to_owned(), row)),
            )
            .await
    }

    async fn call(&self, group: Option<NodeId>, operation: Operation) -> Result<Value> {
        self.call_with(group, operation, |_| false).await
    }

    async fn create(&self, name: &str) -> Result<NodeId> {
        let value = self
            .call(
                None,
                Operation::Create {
                    name: name.into(),
                    channel: "example.team".parse().unwrap(),
                },
            )
            .await?;
        Ok(serde_json::from_value(value["group"].clone())?)
    }

    async fn write(&self, group: NodeId, body: EventBody) -> Result<String> {
        let value = self.call(Some(group), Operation::Write(body)).await?;
        Ok(value["event"].as_str().unwrap().to_owned())
    }

    fn file_count(&self) -> usize {
        std::fs::read_dir(&self.service.directory).map_or(0, |entries| {
            entries
                .filter(|entry| {
                    entry
                        .as_ref()
                        .unwrap()
                        .path()
                        .extension()
                        .is_some_and(|ext| ext == "json")
                })
                .count()
        })
    }

    fn names(&self, event: &str) -> Vec<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name == event)
            .map(|(_, row)| row.clone())
            .collect()
    }
}

fn id_of(wire: [u8; 32]) -> NodeId {
    hex::encode(wire).parse().unwrap()
}

#[tokio::test]
async fn group_replace_leaves_the_file_untouched_when_the_add_hits_the_author_cap() {
    use pathweft_core::group::MAX_AUTHOR_EVENTS;

    let dir = Dir::new();
    let rig = rig(&dir);
    let group = rig.create("Bounded history").await.unwrap();
    let path = rig.service.directory.join(format!("{group}.json"));
    let old = identity(2);
    let new = identity(3);
    let mut log = Group::open(&path, rig.owner.id(), group).unwrap();
    let mut parent = *group.as_bytes();
    for index in 1..MAX_AUTHOR_EVENTS - 1 {
        let body = match index {
            1 => EventBody::Add {
                identity: old.public_key(),
                replaces: None,
                label: String::new(),
            },
            _ if index % 2 == 0 => EventBody::Promote(old.id()),
            _ => EventBody::Demote(old.id()),
        };
        let event = Event::sign(&rig.owner, *group.as_bytes(), &[parent], body).unwrap();
        log.append_local(*group.as_bytes(), &event).unwrap();
        parent = event.id();
    }
    log.save(&path, rig.owner.id(), group).unwrap();
    let before = std::fs::read(&path).unwrap();
    rig.events.lock().unwrap().clear();
    let error = rig
        .call(
            Some(group),
            Operation::Replace {
                old: old.id(),
                new: new.public_key(),
            },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("author_cap"), "{error}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(rig.events.lock().unwrap().is_empty());
}

/// A group created by `author` that adds the owner (and, when asked, removes the owner again),
/// as the hex copies an owner would import.
fn foreign_group(
    author: &Identity,
    owner: &Identity,
    name: &str,
    removed: bool,
) -> (NodeId, Vec<String>) {
    let create = Event::sign(
        author,
        [0; 32],
        &[],
        EventBody::Create {
            name: name.into(),
            channel: "example.team".parse().unwrap(),
            creator_identity: author.public_key(),
            nonce: [7; 16],
        },
    )
    .unwrap();
    let add = Event::sign(
        author,
        create.id(),
        &[create.id()],
        EventBody::Add {
            identity: owner.public_key(),
            replaces: None,
            label: "me".into(),
        },
    )
    .unwrap();
    let mut events = vec![create.clone(), add.clone()];
    if removed {
        events.push(
            Event::sign(
                author,
                create.id(),
                &[add.id()],
                EventBody::Remove(owner.id()),
            )
            .unwrap(),
        );
    }
    (
        id_of(create.id()),
        events
            .iter()
            .map(|event| hex::encode(event.wire()))
            .collect(),
    )
}

async fn import(rig: &Rig, group: NodeId, events: &[String]) -> Result<Value> {
    rig.call(
        Some(group),
        Operation::Ingest {
            sender: identity(2).id(),
            events: events.to_vec(),
        },
    )
    .await
}

fn summary(rig: &Rig) -> Value {
    rig.service.admission.summary()
}

// ----- step 1: admission -----------------------------------------------------------------------

#[tokio::test]
async fn the_seventeenth_group_id_is_refused_and_nothing_is_written() {
    let dir = Dir::new();
    let rig = rig(&dir);
    for index in 0..MAX_GROUP_FILES {
        rig.create(&format!("Group {index}")).await.unwrap();
    }
    assert_eq!(rig.file_count(), MAX_GROUP_FILES);
    let before = std::fs::read(store_file(&dir)).ok();
    let error = rig.create("One too many").await.unwrap_err().to_string();
    assert!(error.contains("group limit reached"), "{error}");
    // Owner import of a new group goes through the same check, before any write.
    let (group, events) = foreign_group(&identity(2), &identity(1), "Imported", false);
    let error = import(&rig, group, &events).await.unwrap_err().to_string();
    assert!(error.contains("group limit reached"), "{error}");
    assert!(!rig.service.directory.join(format!("{group}.json")).exists());
    assert_eq!(rig.file_count(), MAX_GROUP_FILES);
    assert!(!rig.service.knows_group(group));
    assert_eq!(
        summary(&rig),
        json!({"limit":16,"files":16,"reserved":0,"over_limit":false})
    );
    // The refused attempts left the store as it was: no reservation is kept.
    assert_eq!(std::fs::read(store_file(&dir)).ok(), before);
    // An existing group still takes owner commands and imports.
    let existing = rig
        .service
        .held
        .lock()
        .unwrap()
        .iter()
        .next()
        .copied()
        .unwrap();
    rig.write(
        existing,
        EventBody::Add {
            identity: identity(2).public_key(),
            replaces: None,
            label: "friend".into(),
        },
    )
    .await
    .unwrap();
}

fn store_file(dir: &Dir) -> PathBuf {
    admission::store_path(&dir.control()).unwrap()
}

#[tokio::test]
async fn left_removed_and_unreadable_files_count_and_nothing_is_deleted() {
    let dir = Dir::new();
    let rig = rig(&dir);
    // A group the owner was removed from, and a group file that cannot be read.
    let (removed, events) = foreign_group(&identity(2), &identity(1), "Removed", true);
    import(&rig, removed, &events).await.unwrap();
    let junk = id_of(Sha256::digest(b"junk").into());
    storage::private_directory(&rig.service.directory).unwrap();
    storage::write_private_state(
        &rig.service.directory.join(format!("{junk}.json")),
        rig.owner.id(),
        b"{}",
        STATE_BYTES,
    )
    .unwrap();
    // A restart counts both: they were found by name only.
    let rig = Rig {
        service: {
            let mut service = Groups::new(&dir.control(), rig.owner.id(), false).unwrap();
            service.bind_state_lock(&rig._lock);
            service
        },
        ..rig
    };
    assert_eq!(summary(&rig)["files"], 2);
    for index in 0..MAX_GROUP_FILES - 2 {
        rig.create(&format!("Group {index}")).await.unwrap();
    }
    assert!(rig.create("Over").await.is_err());
    // The removed group and the unreadable file are still there, unchanged and readable on
    // request (the unreadable one is reported, not deleted).
    assert!(
        rig.service
            .directory
            .join(format!("{removed}.json"))
            .exists()
    );
    assert!(rig.service.directory.join(format!("{junk}.json")).exists());
    let shown = rig
        .call(Some(removed), Operation::Show { start: 0 })
        .await
        .unwrap();
    assert_eq!(shown["owner_is_member"], false);
    let listed = rig.call(None, Operation::List { start: 0 }).await.unwrap();
    assert_eq!(listed["admission"]["files"], 16);
    assert!(
        rig.names("group_state_unreadable")
            .iter()
            .any(|row| row["group"] == json!(junk))
    );
}

#[tokio::test]
async fn state_above_the_limit_stays_usable_and_new_ids_are_refused() {
    let dir = Dir::new();
    let other = Dir::new();
    let first = rig(&dir);
    let extra = rig(&other);
    let mut groups = Vec::new();
    for index in 0..MAX_GROUP_FILES {
        groups.push(first.create(&format!("Group {index}")).await.unwrap());
    }
    // Files from an older, uncapped node: four more for the same owner.
    let mut copied = Vec::new();
    for index in 0..4 {
        let group = extra.create(&format!("Old {index}")).await.unwrap();
        let name = format!("{group}.json");
        std::fs::copy(
            extra.service.directory.join(&name),
            first.service.directory.join(&name),
        )
        .unwrap();
        copied.push(group);
    }
    let restarted = Rig {
        service: {
            let mut service = Groups::new(&dir.control(), first.owner.id(), false).unwrap();
            service.bind_state_lock(&first._lock);
            service
        },
        ..first
    };
    assert_eq!(
        summary(&restarted),
        json!({"limit":16,"files":20,"reserved":0,"over_limit":true})
    );
    // Over-cap groups stay readable and repairable.
    let listed = restarted
        .call(None, Operation::List { start: 0 })
        .await
        .unwrap();
    assert_eq!(listed["groups"].as_array().unwrap().len(), 20);
    restarted
        .call(Some(copied[0]), Operation::Show { start: 0 })
        .await
        .unwrap();
    restarted
        .call(Some(copied[0]), Operation::Export { start: 0 })
        .await
        .unwrap();
    restarted
        .write(
            copied[0],
            EventBody::Add {
                identity: identity(2).public_key(),
                replaces: None,
                label: "friend".into(),
            },
        )
        .await
        .unwrap();
    let again = import(
        &restarted,
        copied[1],
        &[hex::encode(
            restarted
                .call(Some(copied[1]), Operation::Export { start: 0 })
                .await
                .unwrap()["events"][0]
                .as_str()
                .map(|hex| hex.to_owned())
                .unwrap(),
        )],
    )
    .await;
    assert!(again.is_ok(), "{again:?}");
    // New IDs are refused, by create and by import.
    assert!(restarted.create("New").await.is_err());
    let (group, events) = foreign_group(&identity(2), &identity(1), "New import", false);
    assert!(import(&restarted, group, &events).await.is_err());
    assert_eq!(restarted.file_count(), 20);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_creates_and_imports_at_the_limit_admit_exactly_one() {
    let dir = Dir::new();
    let rig = Arc::new(rig(&dir));
    for index in 0..MAX_GROUP_FILES - 1 {
        rig.create(&format!("Group {index}")).await.unwrap();
    }
    let mut jobs = Vec::new();
    for index in 0..6 {
        let rig = Arc::clone(&rig);
        jobs.push(tokio::spawn(async move {
            rig.create(&format!("Race {index}")).await.map(|_| ())
        }));
    }
    for index in 0..6 {
        let rig = Arc::clone(&rig);
        jobs.push(tokio::spawn(async move {
            let name = format!("Import {index}");
            let (group, events) = foreign_group(&identity(2), &identity(1), &name, false);
            import(&rig, group, &events).await.map(|_| ())
        }));
    }
    let mut admitted = 0;
    for job in jobs {
        if job.await.unwrap().is_ok() {
            admitted += 1;
        }
    }
    assert_eq!(admitted, 1);
    assert_eq!(rig.file_count(), MAX_GROUP_FILES);
    assert_eq!(summary(&rig)["reserved"], 0);
    // After a restart the count is the same: no phantom reservation, no lost file.
    let reopened = Groups::new(&dir.control(), rig.owner.id(), false).unwrap();
    assert_eq!(reopened.held.lock().unwrap().len(), MAX_GROUP_FILES);
}

#[test]
fn a_reservation_in_flight_holds_its_place_until_it_commits_or_drops() {
    let dir = Dir::new();
    let owner = identity(1);
    let held = Arc::new(Mutex::new(
        (1..MAX_GROUP_FILES as u8)
            .map(|seed| id_of([seed; 32]))
            .collect::<HashSet<_>>(),
    ));
    let admission =
        Arc::new(Admission::open(&dir.control(), owner.id(), Arc::clone(&held)).unwrap());
    assert_eq!(held.lock().unwrap().len(), MAX_GROUP_FILES - 1);
    // One place is left. While its reservation is alive (no file yet), nobody else gets it.
    let first = admission
        .reserve(id_of([100; 32]), Reserved::Create)
        .unwrap();
    assert_eq!(admission.summary()["reserved"], 1);
    assert!(
        admission
            .reserve(id_of([101; 32]), Reserved::Ingest)
            .is_err()
    );
    // Dropping it without a saved file gives the place back.
    drop(first);
    assert_eq!(admission.summary()["reserved"], 0);
    let second = admission
        .reserve(id_of([101; 32]), Reserved::Ingest)
        .unwrap();
    assert!(
        admission
            .reserve(id_of([102; 32]), Reserved::Create)
            .is_err()
    );
    // Committing turns it into a kept file: the place stays taken, the reservation is gone.
    second.commit();
    assert_eq!(held.lock().unwrap().len(), MAX_GROUP_FILES);
    assert_eq!(admission.summary()["reserved"], 0);
    assert!(
        admission
            .reserve(id_of([102; 32]), Reserved::Create)
            .is_err()
    );
    // The same ID cannot be admitted twice.
    assert!(
        admission
            .reserve(id_of([101; 32]), Reserved::Create)
            .is_err()
    );
}

#[tokio::test]
async fn a_failed_save_gives_the_place_back() {
    let dir = Dir::new();
    let rig = rig(&dir);
    for index in 0..MAX_GROUP_FILES - 1 {
        rig.create(&format!("Group {index}")).await.unwrap();
    }
    let (blocked, events) = foreign_group(&identity(2), &identity(1), "Blocked write", false);
    // A directory where the temporary file belongs makes the first save fail.
    let path = rig.service.directory.join(format!("{blocked}.json"));
    std::fs::create_dir(storage::temporary_path(&path, rig.owner.id())).unwrap();
    assert!(import(&rig, blocked, &events).await.is_err());
    assert!(!path.exists());
    assert!(!rig.service.knows_group(blocked));
    assert_eq!(summary(&rig)["files"], 15);
    assert_eq!(summary(&rig)["reserved"], 0);
    // The place is free for another group.
    let (next, events) = foreign_group(&identity(2), &identity(1), "Second try", false);
    import(&rig, next, &events).await.unwrap();
    assert_eq!(summary(&rig)["files"], 16);
}

#[tokio::test]
async fn an_interrupted_reservation_is_reconciled_at_startup() {
    let dir = Dir::new();
    let owner = identity(1);
    let held = Arc::new(Mutex::new(HashSet::new()));
    let admission =
        Arc::new(Admission::open(&dir.control(), owner.id(), Arc::clone(&held)).unwrap());
    let finished = id_of([1; 32]);
    let abandoned = id_of([2; 32]);
    // "Crash" after the durable mark: the reservations are forgotten, not finished.
    std::mem::forget(admission.reserve(finished, Reserved::Create).unwrap());
    std::mem::forget(admission.reserve(abandoned, Reserved::Ingest).unwrap());
    let directory = storage::state_path(&dir.control(), ".groups").unwrap();
    storage::private_directory(&directory).unwrap();
    // The first one got its file; the second only left a temporary file behind.
    std::fs::write(directory.join(format!("{finished}.json")), b"{}").unwrap();
    let leftover =
        storage::temporary_path(&directory.join(format!("{abandoned}.json")), owner.id());
    std::fs::write(&leftover, b"partial").unwrap();
    std::fs::set_permissions(
        &leftover,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    drop(admission);

    let lock = Arc::new(std::fs::File::create(dir.0.join("control.lock")).unwrap());
    let mut service = Groups::new(&dir.control(), owner.id(), false).unwrap();
    service.bind_state_lock(&lock);
    // Before reconciling, a stale mark counts for nothing.
    assert_eq!(service.admission.summary()["files"], 1);
    assert_eq!(service.admission.summary()["reserved"], 0);
    let reconciled = service.reconcile().unwrap();
    assert_eq!(
        reconciled,
        Reconciled {
            completed: 1,
            abandoned: 1
        }
    );
    assert!(!leftover.exists());
    assert!(directory.join(format!("{finished}.json")).exists());
    // The store no longer lists a reservation: a second start finds nothing to do.
    assert_eq!(service.reconcile().unwrap(), Reconciled::default());
    let again = Groups::new(&dir.control(), owner.id(), false).unwrap();
    assert_eq!(again.reconcile().unwrap(), Reconciled::default());
}

#[test]
fn the_store_is_versioned_atomic_and_never_replaced_when_it_cannot_be_read() {
    let dir = Dir::new();
    let owner = identity(1);
    let path = store_file(&dir);
    // Nothing exists until something is decided or reserved.
    let service = Groups::new(&dir.control(), owner.id(), false).unwrap();
    assert!(!path.exists());
    assert!(!service.directory.exists());
    drop(service);
    // Looking for a store needs no folder and creates none.
    let missing = dir.0.join("missing").join("control");
    assert!(Groups::new(&missing, owner.id(), false).is_ok());
    assert!(admission::saved_state(&missing, &dir.0.join("missing").join("groups")).is_ok());
    assert!(!dir.0.join("missing").exists());

    for (content, expect) in [
        (
            r#"{"version":3,"owner":"x","future":true}"#,
            "invalid private state",
        ),
        (r#"{"owner":"x"}"#, "version none"),
        ("not json", "unreadable"),
        (r#"{"version":99,"unknown":0}"#, "version 99"),
        (r#"{"version":3,"unknown":0}"#, "invalid private state"),
    ] {
        storage::write_private_state(&path, owner.id(), content.as_bytes(), STORE_BYTES_FOR_TESTS)
            .unwrap();
        let error = Groups::new(&dir.control(), owner.id(), false)
            .err()
            .expect("an unreadable store stops the node")
            .to_string();
        assert!(
            error.contains(expect) || format!("{error:?}").contains(expect),
            "{error}"
        );
        // Never treated as empty, never overwritten.
        assert_eq!(std::fs::read(&path).unwrap(), content.as_bytes());
    }
    // A store written for another identity is refused as well.
    let other = identity(9);
    let foreign = serde_json::to_vec(&json!({
        "version":storage::version::ADMISSION,"owner":other.id(),"reservations":{},"decisions":[]
    }))
    .unwrap();
    storage::write_private_state(&path, owner.id(), &foreign, STORE_BYTES_FOR_TESTS).unwrap();
    assert!(Groups::new(&dir.control(), owner.id(), false).is_err());
    // The public-relay count sees it too, and an unreadable one is an error, not zero.
    assert!(admission::saved_state(&dir.control(), &dir.0.join("none")).is_ok());
    storage::write_private_state(&path, owner.id(), b"not json", STORE_BYTES_FOR_TESTS).unwrap();
    assert!(admission::saved_state(&dir.control(), &dir.0.join("none")).is_err());
}

const STORE_BYTES_FOR_TESTS: usize = 1 << 20;

#[test]
fn a_failed_store_write_changes_nothing_in_memory() {
    let dir = Dir::new();
    let owner = identity(1);
    let held = Arc::new(Mutex::new(HashSet::new()));
    let admission =
        Arc::new(Admission::open(&dir.control(), owner.id(), Arc::clone(&held)).unwrap());
    let path = store_file(&dir);
    std::fs::create_dir(storage::temporary_path(&path, owner.id())).unwrap();
    let decision = Decision {
        group: id_of([1; 32]),
        old: id_of([2; 32]),
        new: id_of([3; 32]),
        event: hex::encode([4; 32]),
        outcome: Outcome::Rejected,
    };
    assert!(admission.decide(decision).is_err());
    assert!(admission.all_decisions().is_empty());
    assert!(admission.reserve(id_of([5; 32]), Reserved::Create).is_err());
    assert_eq!(admission.summary()["reserved"], 0);
    assert!(!path.exists());
}

// ----- step 1: public relay --------------------------------------------------------------------

#[test]
fn a_public_relay_start_check_counts_group_files_and_the_store() {
    let dir = Dir::new();
    let owner = identity(1);
    let groups = storage::state_path(&dir.control(), ".groups").unwrap();
    // Nothing: the check finds nothing and creates nothing.
    assert!(
        admission::saved_state(&dir.control(), &groups)
            .unwrap()
            .is_empty()
    );
    assert!(!groups.exists());
    storage::private_directory(&groups).unwrap();
    for seed in [1_u8, 2, 3] {
        std::fs::write(
            groups.join(format!("{}.json", id_of([seed; 32]))),
            b"garbage",
        )
        .unwrap();
    }
    std::fs::write(groups.join("notes.json"), b"x").unwrap();
    std::fs::write(groups.join("readme.txt"), b"x").unwrap();
    let counts = admission::saved_state(&dir.control(), &groups).unwrap();
    // Unreadable files count; files that are not named like a group do not.
    assert_eq!(
        (counts.files, counts.decisions, counts.reservations),
        (3, 0, 0)
    );
    let held = Arc::new(Mutex::new(HashSet::new()));
    let admission = Arc::new(Admission::open(&dir.control(), owner.id(), held).unwrap());
    admission
        .decide(Decision {
            group: id_of([1; 32]),
            old: id_of([2; 32]),
            new: id_of([3; 32]),
            event: hex::encode([4; 32]),
            outcome: Outcome::Approved,
        })
        .unwrap();
    let counts = admission::saved_state(&dir.control(), &groups).unwrap();
    assert_eq!((counts.files, counts.decisions), (3, 1));
}

#[tokio::test]
async fn a_public_relay_refuses_every_group_request_before_anything_is_written() {
    let dir = Dir::new();
    let rig = rig_with(&dir, true);
    let group = id_of([9; 32]);
    let operations = vec![
        (
            None,
            Operation::Create {
                name: "Nope".into(),
                channel: "example.team".parse().unwrap(),
            },
        ),
        (None, Operation::List { start: 0 }),
        (
            None,
            Operation::Keys {
                group: None,
                start: 0,
            },
        ),
        (Some(group), Operation::Show { start: 0 }),
        (Some(group), Operation::Export { start: 0 }),
        (
            Some(group),
            Operation::Ingest {
                sender: identity(2).id(),
                events: vec!["00".into()],
            },
        ),
        (Some(group), Operation::Write(EventBody::Leave)),
        (
            Some(group),
            Operation::KeyDecision {
                old: id_of([1; 32]),
                new: id_of([2; 32]),
                event: hex::encode([3; 32]),
                approve: true,
            },
        ),
        (
            Some(group),
            Operation::NetworkEvents {
                sender: identity(2).id(),
                events: vec!["AA".into()],
            },
        ),
    ];
    for (group, operation) in operations {
        let error = rig.call(group, operation).await.unwrap_err().to_string();
        assert!(
            error.contains("public_relay is for dedicated relay devices only")
                && error.contains("public_relay is on"),
            "{error}"
        );
    }
    // Nothing was created: no group folder, no store.
    assert!(!rig.service.directory.exists());
    assert!(!store_file(&dir).exists());
}

// ----- step 2: keys ----------------------------------------------------------------------------

struct Replacement {
    group: NodeId,
    old: Identity,
    new: Identity,
    event: String,
}

/// A group where the owner (admin) adds `old`, removes it and adds `new` as its replacement:
/// the remove-old and add-new bundle of the membership spec.
async fn replacement(rig: &Rig, name: &str, old_seed: u8, new_seed: u8) -> Replacement {
    let group = rig.create(name).await.unwrap();
    let (old, new) = (identity(old_seed), identity(new_seed));
    rig.write(
        group,
        EventBody::Add {
            identity: old.public_key(),
            replaces: None,
            label: "old".into(),
        },
    )
    .await
    .unwrap();
    rig.write(group, EventBody::Remove(old.id())).await.unwrap();
    let event = rig
        .write(
            group,
            EventBody::Add {
                identity: new.public_key(),
                replaces: Some(old.id()),
                label: "new".into(),
            },
        )
        .await
        .unwrap();
    Replacement {
        group,
        old,
        new,
        event,
    }
}

async fn keys(rig: &Rig) -> Vec<Value> {
    rig.call(
        None,
        Operation::Keys {
            group: None,
            start: 0,
        },
    )
    .await
    .unwrap()["keys"]
        .as_array()
        .unwrap()
        .clone()
}

async fn decide(rig: &Rig, r: &Replacement, approve: bool) -> Result<Value> {
    rig.call(
        Some(r.group),
        Operation::KeyDecision {
            old: r.old.id(),
            new: r.new.id(),
            event: r.event.clone(),
            approve,
        },
    )
    .await
}

#[tokio::test]
async fn a_replacement_identity_is_listed_as_pending_with_both_identities() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let r = replacement(&rig, "Team", 3, 4).await;
    // The log accepted the replacement and the owner was told once.
    let pending = rig.names("key_changed_pending");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["event"], json!(r.event));
    let rows = keys(&rig).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row["group"], json!(r.group));
    assert_eq!(row["old"], json!(r.old.id()));
    assert_eq!(row["new"], json!(r.new.id()));
    assert_eq!(row["event"], json!(r.event));
    assert_eq!(row["introduced_by"], json!(rig.owner.id()));
    assert_eq!(row["state"], "pending");
    assert_eq!(row["current"], true);
    assert_eq!(row["identity"], json!(r.new.public_key()));
    assert_eq!(row["old_identity"], json!(r.old.public_key()));
    let code =
        |key: PublicKey| pathweft_core::verification_code(&rig.owner.public_key(), &key).unwrap();
    assert_eq!(row["verification_code"], json!(code(r.new.public_key())));
    assert_eq!(
        row["old_verification_code"],
        json!(code(r.old.public_key()))
    );
    assert_eq!(row["old_blocked"], false);
    // `group show` carries the same state, and the count.
    let shown = rig
        .call(Some(r.group), Operation::Show { start: 0 })
        .await
        .unwrap();
    let member = shown["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["member"] == json!(r.new.id()))
        .unwrap();
    assert_eq!(member["key"]["state"], "pending");
    assert_eq!(member["key"]["old"], json!(r.old.id()));
    assert_eq!(member["identity"], json!(r.new.public_key()));
    assert_eq!(shown["key_changes"]["pending"], 1);
    // An ordinary member has no `key` object, so two nodes with the same log print the same.
    let owner_row = shown["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["member"] == json!(rig.owner.id()))
        .unwrap();
    assert!(owner_row.get("key").is_none());
    // Status counts the key, and the group-only peer.
    let status = rig
        .service
        .status(rig.owner.id(), &rig.contacts.read().unwrap());
    assert_eq!(status["keys"]["pending"], 1);
    assert_eq!(status["keys"]["group_only_peers"], 1);
    assert_eq!(status["admission"]["files"], 1);
}

#[tokio::test]
async fn the_group_only_lookup_gives_the_full_identity_and_the_introduction() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let r = replacement(&rig, "Team", 3, 4).await;
    let contacts = rig.contacts.read().unwrap().clone();
    let entries = rig.service.lookup(rig.owner.id(), r.new.id(), &contacts);
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry.group, r.group);
    assert_eq!(entry.introduction.identity, r.new.public_key());
    assert_eq!(hex::encode(entry.introduction.event), r.event);
    assert_eq!(entry.introduction.introduced_by, rig.owner.id());
    assert_eq!(entry.introduction.replaces, Some(r.old.id()));
    assert_eq!(entry.key, Some(KeyState::Pending));
    // The former identity is no longer a member and has no entry.
    assert!(
        rig.service
            .lookup(rig.owner.id(), r.old.id(), &contacts)
            .is_empty()
    );
    // A node that is not a member of the group sees nothing.
    assert!(
        rig.service
            .lookup(identity(9).id(), r.new.id(), &contacts)
            .is_empty()
    );
}

#[tokio::test]
async fn approval_names_the_exact_introduction_and_changes_nothing_else() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let r = replacement(&rig, "Team", 3, 4).await;
    // A second group introduces the same new identity with its own add event.
    let other = replacement(&rig, "Other", 3, 4).await;
    let group_file = rig.service.directory.join(format!("{}.json", r.group));
    let before_file = std::fs::read(&group_file).unwrap();
    let contacts_before = rig.contacts.read().unwrap().clone();
    let store_before = std::fs::read(store_file(&dir)).ok();
    // Every inexact name is refused.
    for (group, old, new, event) in [
        (r.group, identity(9).id(), r.new.id(), r.event.clone()),
        (r.group, r.old.id(), identity(9).id(), r.event.clone()),
        (r.group, r.old.id(), r.new.id(), other.event.clone()),
        (r.group, r.old.id(), r.new.id(), "zz".into()),
        (other.group, r.old.id(), r.new.id(), r.event.clone()),
    ] {
        let attempt = rig
            .call(
                Some(group),
                Operation::KeyDecision {
                    old,
                    new,
                    event,
                    approve: true,
                },
            )
            .await;
        assert!(attempt.is_err());
    }
    assert!(rig.service.admission.all_decisions().is_empty());
    assert_eq!(std::fs::read(store_file(&dir)).ok(), store_before);

    let value = decide(&rig, &r, true).await.unwrap();
    assert_eq!(value["key"]["state"], "approved");
    assert_eq!(rig.names("key_change_approved").len(), 1);
    // This group only: the other group's introduction is still pending, the contact book is
    // as it was, and the group file's signed bytes are untouched.
    let rows = keys(&rig).await;
    let state = |group: NodeId| {
        rows.iter()
            .find(|row| row["group"] == json!(group))
            .unwrap()["state"]
            .clone()
    };
    assert_eq!(state(r.group), "approved");
    assert_eq!(state(other.group), "pending");
    assert_eq!(*rig.contacts.read().unwrap(), contacts_before);
    assert_eq!(std::fs::read(&group_file).unwrap(), before_file);

    // The decision survives a restart.
    let restarted = Rig {
        service: {
            let mut service = Groups::new(&dir.control(), rig.owner.id(), false).unwrap();
            service.bind_state_lock(&rig._lock);
            service
        },
        ..rig
    };
    let rows = keys(&restarted).await;
    let after = rows
        .iter()
        .find(|row| row["group"] == json!(r.group))
        .unwrap();
    assert_eq!(after["state"], "approved");
    // The status counts it.
    let status = restarted
        .service
        .status(restarted.owner.id(), &restarted.contacts.read().unwrap());
    assert_eq!(status["keys"]["groups_checked"], 2);
    assert_eq!(status["keys"]["approved"], 1);
    assert_eq!(status["keys"]["pending"], 1);
}

#[tokio::test]
async fn a_rejection_is_kept_and_not_asked_again_after_retry_or_restart() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let r = replacement(&rig, "Team", 3, 4).await;
    decide(&rig, &r, false).await.unwrap();
    assert_eq!(rig.names("key_change_rejected").len(), 1);
    let state = |rows: &[Value]| rows[0]["state"].clone();
    assert_eq!(state(&keys(&rig).await), "rejected");
    // A retry of the same introduction: copies the node already holds change nothing and ask
    // nothing.
    let exported = rig
        .call(Some(r.group), Operation::Export { start: 0 })
        .await
        .unwrap();
    let events: Vec<String> = exported["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event.as_str().unwrap().to_owned())
        .collect();
    let asked = rig.names("key_changed_pending").len();
    for chunk in events.chunks(3) {
        import(&rig, r.group, chunk).await.unwrap();
    }
    assert_eq!(rig.names("key_changed_pending").len(), asked);
    // A restart rebuilds the state without asking again either.
    let restarted = Rig {
        service: {
            let mut service = Groups::new(&dir.control(), rig.owner.id(), false).unwrap();
            service.bind_state_lock(&rig._lock);
            service
        },
        events: Events::default(),
        ..rig
    };
    assert_eq!(state(&keys(&restarted).await), "rejected");
    for chunk in events.chunks(3) {
        import(&restarted, r.group, chunk).await.unwrap();
    }
    assert!(restarted.names("key_changed_pending").is_empty());
    // The owner can still change their mind, explicitly.
    decide(&restarted, &r, true).await.unwrap();
    assert_eq!(state(&keys(&restarted).await), "approved");
}

#[test]
fn a_decided_introduction_is_not_announced_as_pending_again() {
    let group = id_of([1; 32]);
    let (old, new) = (id_of([2; 32]), id_of([3; 32]));
    let event = hex::encode([4; 32]);
    let pending = |event: &str| {
        (
            "key_changed_pending",
            json!({"event":event,"member":new,"old":old,"new":new,"by":id_of([5; 32])}),
        )
    };
    let decisions = vec![Decision {
        group,
        old,
        new,
        event: event.clone(),
        outcome: Outcome::Rejected,
    }];
    let other_event = hex::encode([6; 32]);
    let changes = vec![
        pending(&event),
        pending(&other_event),
        ("member_added", json!({"event":event})),
    ];
    let kept = keys::without_decided(changes, group, &decisions, |_, _| false);
    // The decided introduction is dropped; a different add event asks afresh; other reports stay.
    assert_eq!(kept.len(), 2);
    assert!(kept.iter().any(|(name, row)| *name == "key_changed_pending" && row["event"] == json!(other_event)));
    assert!(kept.iter().any(|(name, _)| *name == "member_added"));
    // A decision in another group does not silence this one.
    let elsewhere =
        keys::without_decided(vec![pending(&event)], id_of([9; 32]), &decisions, |_, _| {
            false
        });
    assert_eq!(elsewhere.len(), 1);
}

#[tokio::test]
async fn a_blocked_old_identity_is_reported_and_the_block_list_is_never_touched() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let r = replacement(&rig, "Team", 3, 4).await;
    let old = r.old.id();
    let value = rig
        .call_with(
            Some(r.group),
            Operation::KeyDecision {
                old: r.old.id(),
                new: r.new.id(),
                event: r.event.clone(),
                approve: true,
            },
            |id| *id == old,
        )
        .await
        .unwrap();
    assert_eq!(value["key"]["old_blocked"], true);
    assert_eq!(value["key"]["new_blocked"], false);
    let rows = rig
        .call_with(
            None,
            Operation::Keys {
                group: None,
                start: 0,
            },
            |id| *id == old,
        )
        .await
        .unwrap();
    assert_eq!(rows["keys"][0]["old_blocked"], true);
    assert_eq!(rows["keys"][0]["new_blocked"], false);
    let shown = rig
        .call_with(Some(r.group), Operation::Show { start: 0 }, |id| *id == old)
        .await
        .unwrap();
    let member = shown["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["member"] == json!(r.new.id()))
        .unwrap();
    assert_eq!(member["key"]["old_blocked"], true);
}

#[tokio::test]
async fn pinning_the_exact_new_identity_shows_verified_and_a_decision_still_wins() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let r = replacement(&rig, "Team", 3, 4).await;
    assert_eq!(keys(&rig).await[0]["state"], "pending");
    rig.contacts
        .write()
        .unwrap()
        .insert(r.new.id(), r.new.public_key());
    assert_eq!(keys(&rig).await[0]["state"], "verified");
    decide(&rig, &r, false).await.unwrap();
    assert_eq!(keys(&rig).await[0]["state"], "rejected");
}

#[tokio::test]
async fn an_approval_applies_only_while_that_add_is_current() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let r = replacement(&rig, "Team", 3, 4).await;
    decide(&rig, &r, true).await.unwrap();
    // The admin removes the replacement and adds it again: a new add event, a new question.
    rig.write(r.group, EventBody::Remove(r.new.id()))
        .await
        .unwrap();
    assert!(decide(&rig, &r, true).await.is_err());
    let again = rig
        .write(
            r.group,
            EventBody::Add {
                identity: r.new.public_key(),
                replaces: Some(r.old.id()),
                label: "again".into(),
            },
        )
        .await
        .unwrap();
    assert_ne!(again, r.event);
    let rows = keys(&rig).await;
    let current: Vec<_> = rows.iter().filter(|row| row["current"] == true).collect();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0]["event"], json!(again));
    assert_eq!(current[0]["state"], "pending");
    let old_row = rows.iter().find(|row| row["current"] == false).unwrap();
    assert_eq!(old_row["event"], json!(r.event));
    assert_eq!(old_row["state"], "approved");
}

#[tokio::test]
async fn only_a_member_decides_and_never_about_their_own_identity() {
    let dir = Dir::new();
    let rig = rig(&dir);
    // The owner was removed from this group.
    let (removed, events) = foreign_group(&identity(2), &identity(1), "Removed", true);
    import(&rig, removed, &events).await.unwrap();
    let attempt = rig
        .call(
            Some(removed),
            Operation::KeyDecision {
                old: identity(3).id(),
                new: identity(4).id(),
                event: hex::encode([1; 32]),
                approve: true,
            },
        )
        .await;
    assert!(
        attempt
            .unwrap_err()
            .to_string()
            .contains("not a group member")
    );
    let r = replacement(&rig, "Team", 3, 4).await;
    let own = rig
        .call(
            Some(r.group),
            Operation::KeyDecision {
                old: r.old.id(),
                new: rig.owner.id(),
                event: r.event.clone(),
                approve: true,
            },
        )
        .await;
    assert!(own.unwrap_err().to_string().contains("own identity"));
    // No row is listed for a group the owner is not in.
    assert!(
        keys(&rig)
            .await
            .iter()
            .all(|row| row["group"] != json!(removed))
    );
}

#[tokio::test]
async fn keys_can_be_listed_for_one_group_and_unknown_groups_are_refused() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let first = replacement(&rig, "One", 3, 4).await;
    let second = replacement(&rig, "Two", 5, 6).await;
    let one = rig
        .call(
            None,
            Operation::Keys {
                group: Some(first.group),
                start: 0,
            },
        )
        .await
        .unwrap();
    assert_eq!(one["keys"].as_array().unwrap().len(), 1);
    assert_eq!(one["keys"][0]["group"], json!(first.group));
    assert_eq!(keys(&rig).await.len(), 2);
    let unknown = rig
        .call(
            None,
            Operation::Keys {
                group: Some(id_of([8; 32])),
                start: 0,
            },
        )
        .await;
    assert!(unknown.is_err());
    let _ = second;
}

#[tokio::test]
async fn show_with_a_full_group_of_replacements_fits_the_control_frame() {
    let owner = identity(1);
    let mut log = Group::default();
    let create = Event::sign(
        &owner,
        [0; 32],
        &[],
        EventBody::Create {
            name: "Full".into(),
            channel: "example.team".parse().unwrap(),
            creator_identity: owner.public_key(),
            nonce: [1; 16],
        },
    )
    .unwrap();
    let group = id_of(create.id());
    let now = Now {
        wall: None,
        start: Uuid::nil(),
        elapsed: 0,
    };
    let mut events = vec![create.clone()];
    let mut tip = create.id();
    let label = "L".repeat(32);
    for index in 0..24_u8 {
        let (old, new) = (identity(10 + index), identity(100 + index));
        for body in [
            EventBody::Add {
                identity: old.public_key(),
                replaces: None,
                label: label.clone(),
            },
            EventBody::Remove(old.id()),
            EventBody::Add {
                identity: new.public_key(),
                replaces: Some(old.id()),
                label: label.clone(),
            },
        ] {
            let event = Event::sign(&owner, create.id(), &[tip], body).unwrap();
            tip = event.id();
            events.push(event);
        }
    }
    // Three events per batch keeps the sender under its hourly allowance.
    for chunk in events.chunks(3) {
        log.intake(
            group,
            owner.id(),
            now,
            &serde_json::to_vec(&GroupEvents {
                group_id: group,
                events: chunk
                    .iter()
                    .map(|event| URL_SAFE_NO_PAD.encode(event.wire()))
                    .collect(),
            })
            .unwrap(),
        )
        .unwrap();
    }
    log.recompute(*group.as_bytes());
    assert_eq!(log.resolution.members.len(), 25);
    let decisions = Vec::new();
    let pinned = HashMap::new();
    let view = KeyView {
        owner: owner.id(),
        owner_key: owner.public_key(),
        decisions: &decisions,
        contacts: &pinned,
    };
    let rows = reports::diagnostics(&log.resolution, &BTreeSet::new());
    let shown = finish_page(
        show(group, owner.id(), &log, &rows, &view, None, 0).unwrap(),
        "reports",
    )
    .unwrap();
    assert_eq!(shown["key_changes"]["pending"], 24);
    let bytes = serde_json::to_vec(&crate::Response::success(shown))
        .unwrap()
        .len();
    assert!(
        bytes < crate::wire::MAX_FRAME_BYTES,
        "show of 25 replacements is {bytes} bytes"
    );
    assert_eq!(
        log.resolution
            .members
            .values()
            .filter(|member| member.role == Role::Member)
            .count(),
        24
    );
}

// ----- review fixes (E-7 part 2c, steps 1 and 2) ------------------------------------------------

fn frame(value: &Value) -> usize {
    serde_json::to_vec(&crate::Response::success(value.clone()))
        .unwrap()
        .len()
}

/// The same node after a restart: the files and the store stay, the memory is empty.
fn restarted(rig: Rig, dir: &Dir) -> Rig {
    Rig {
        service: {
            let mut service = Groups::new(&dir.control(), rig.owner.id(), false).unwrap();
            service.bind_state_lock(&rig._lock);
            service
        },
        events: Events::default(),
        ..rig
    }
}

/// A group with 24 replacements (the member cap is 25): owner adds `old`, removes it and adds
/// `new` as its replacement. Seeds `olds + i` and `news + i` name the identities.
async fn full_group(rig: &Rig, name: &str, olds: u8, news: u8) -> NodeId {
    let group = rig.create(name).await.unwrap();
    for index in 0..24_u8 {
        let (old, new) = (identity(olds + index), identity(news + index));
        rig.write(
            group,
            EventBody::Add {
                identity: old.public_key(),
                replaces: None,
                label: "old".into(),
            },
        )
        .await
        .unwrap();
        rig.write(group, EventBody::Remove(old.id())).await.unwrap();
        rig.write(
            group,
            EventBody::Add {
                identity: new.public_key(),
                replaces: Some(old.id()),
                label: "new".into(),
            },
        )
        .await
        .unwrap();
    }
    group
}

#[tokio::test]
async fn every_group_keys_page_fits_the_control_frame_after_the_block_fields_are_added() {
    let dir = Dir::new();
    let rig = rig(&dir);
    full_group(&rig, "One", 10, 100).await;
    full_group(&rig, "Two", 130, 160).await;
    let (mut start, mut rows, mut pages) = (0, 0, Vec::new());
    loop {
        // The block list is asked for every row: `false` is the longest value to print.
        let page = rig
            .call_with(None, Operation::Keys { group: None, start }, |_| false)
            .await
            .unwrap();
        let bytes = frame(&page);
        assert!(
            bytes <= crate::wire::MAX_FRAME_BYTES,
            "page at {start} is {bytes} bytes"
        );
        let listed = page["keys"].as_array().unwrap();
        assert!(
            listed
                .iter()
                .all(|row| row["old_blocked"] == false && row["new_blocked"] == false)
        );
        rows += listed.len();
        pages.push(listed.len());
        assert!(page.get("page_start").is_none());
        match page["next_start"].as_u64() {
            Some(next) => start = usize::try_from(next).unwrap(),
            None => break,
        }
    }
    assert_eq!(rows, 48);
    // 48 rows are more than one control frame can hold (about 40 rows fill a page), so this
    // walked more than one page and the first page was full.
    assert!(pages.len() >= 2 && pages[0] >= 30, "{pages:?}");
}

#[tokio::test]
async fn show_of_a_full_group_fits_the_control_frame_after_annotation() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let group = full_group(&rig, "Full", 10, 100).await;
    let shown = rig
        .call_with(Some(group), Operation::Show { start: 0 }, |_| false)
        .await
        .unwrap();
    assert_eq!(shown["key_changes"]["pending"], 24);
    assert_eq!(shown["members"].as_array().unwrap().len(), 25);
    let keyed: Vec<_> = shown["members"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|member| member.get("key").is_some())
        .collect();
    assert_eq!(keyed.len(), 24);
    assert!(keyed.iter().all(
        |member| member["key"]["old_blocked"] == false && member["key"]["new_blocked"] == false
    ));
    let bytes = frame(&shown);
    assert!(
        bytes <= crate::wire::MAX_FRAME_BYTES,
        "show of 25 members is {bytes} bytes"
    );
    assert!(shown.get("page_start").is_none());
    assert!(shown["next_start"].is_null());
}

#[tokio::test]
async fn group_keys_reads_no_group_file_once_the_state_is_in_memory() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let first = replacement(&rig, "One", 3, 4).await;
    let second = replacement(&rig, "Two", 5, 6).await;
    // A restart: the first request loads each file once.
    let rig = restarted(rig, &dir);
    let page = rig
        .call(
            None,
            Operation::Keys {
                group: None,
                start: 0,
            },
        )
        .await
        .unwrap();
    assert_eq!(page["keys"].as_array().unwrap().len(), 2);
    assert_eq!(page["skipped"], 0);
    // Damage both files: a second page request that read them would find them unreadable.
    for group in [first.group, second.group] {
        let path = rig.service.directory.join(format!("{group}.json"));
        storage::write_private_state(&path, rig.owner.id(), b"damaged", STATE_BYTES).unwrap();
    }
    let page = rig
        .call(
            None,
            Operation::Keys {
                group: None,
                start: 0,
            },
        )
        .await
        .unwrap();
    assert_eq!(page["keys"].as_array().unwrap().len(), 2);
    assert_eq!(page["skipped"], 0);
    assert!(rig.names("group_state_unreadable").is_empty());
    // And so does a request for one group.
    let one = rig
        .call(
            None,
            Operation::Keys {
                group: Some(first.group),
                start: 0,
            },
        )
        .await
        .unwrap();
    assert_eq!(one["keys"].as_array().unwrap().len(), 1);
    // The resolution counter belongs to the operations that resolve a log: none ran.
    assert_eq!(rig.service.resolve_count(), 0);
}

#[tokio::test]
async fn the_startup_load_makes_the_status_and_the_key_list_complete() {
    let dir = Dir::new();
    let rig = rig(&dir);
    replacement(&rig, "One", 3, 4).await;
    replacement(&rig, "Two", 5, 6).await;
    rig.create("Plain").await.unwrap();
    // A third file nobody can read still counts as a kept file.
    let damaged = id_of([9; 32]);
    let path = rig.service.directory.join(format!("{damaged}.json"));
    storage::write_private_state(&path, rig.owner.id(), b"damaged", STATE_BYTES).unwrap();
    let rig = restarted(rig, &dir);
    let status = |rig: &Rig| {
        rig.service
            .status(rig.owner.id(), &rig.contacts.read().unwrap())
    };
    assert_eq!(status(&rig)["keys"]["groups_checked"], 0);
    assert_eq!(status(&rig)["admission"]["files"], 4);
    // The load runs once; groups_checked is then the number of readable groups.
    assert_eq!(rig.service.warm(rig.owner.id()).await.unwrap(), 3);
    assert_eq!(status(&rig)["keys"]["groups_checked"], 3);
    assert_eq!(status(&rig)["keys"]["pending"], 2);
    assert_eq!(rig.service.warm(rig.owner.id()).await.unwrap(), 0);
    // The list is complete and the damaged group is counted, never silently dropped.
    let page = rig
        .call(
            None,
            Operation::Keys {
                group: None,
                start: 0,
            },
        )
        .await
        .unwrap();
    assert_eq!(page["keys"].as_array().unwrap().len(), 2);
    assert_eq!(page["skipped"], 1);
    assert_eq!(rig.names("group_state_unreadable").len(), 1);
    // A public relay loads nothing.
    let relay = rig_with(&Dir::new(), true);
    assert_eq!(relay.service.warm(relay.owner.id()).await.unwrap(), 0);
}

#[tokio::test]
async fn an_unreadable_group_is_an_error_when_named_and_counted_when_not() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let good = replacement(&rig, "Good", 3, 4).await;
    let damaged = id_of([9; 32]);
    let path = rig.service.directory.join(format!("{damaged}.json"));
    storage::write_private_state(&path, rig.owner.id(), b"damaged", STATE_BYTES).unwrap();
    let rig = restarted(rig, &dir);
    let named = rig
        .call(
            None,
            Operation::Keys {
                group: Some(damaged),
                start: 0,
            },
        )
        .await;
    let error = format!("{:#}", named.unwrap_err());
    assert!(error.contains("cannot be read"), "{error}");
    // Without a group the readable rows come back and the count says one group was skipped.
    let all = rig
        .call(
            None,
            Operation::Keys {
                group: None,
                start: 0,
            },
        )
        .await
        .unwrap();
    assert_eq!(all["skipped"], 1);
    assert_eq!(all["keys"].as_array().unwrap().len(), 1);
    assert_eq!(all["keys"][0]["group"], json!(good.group));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_keys_during_a_write_to_the_same_group_is_never_reported_unreadable() {
    let dir = Dir::new();
    let mut rig = rig(&dir);
    let r = replacement(&rig, "Busy", 3, 4).await;
    for round in 0..10_u8 {
        // Every round starts with an empty memory, so the key list reads the file while the
        // write replaces it.
        rig = restarted(rig, &dir);
        let list = |group: Option<NodeId>| rig.call(None, Operation::Keys { group, start: 0 });
        let add = rig.write(
            r.group,
            EventBody::Add {
                identity: identity(50 + round).public_key(),
                replaces: None,
                label: format!("m{round}"),
            },
        );
        let (named, unnamed, written) = tokio::join!(list(Some(r.group)), list(None), add);
        written.unwrap();
        for page in [named.unwrap(), unnamed.unwrap()] {
            assert_eq!(page["skipped"], 0, "round {round}");
            assert_eq!(page["keys"].as_array().unwrap().len(), 1, "round {round}");
        }
        assert!(rig.names("group_state_unreadable").is_empty());
    }
}

// ----- review fixes: failed saves ---------------------------------------------------------------

/// Arms a failure after the rename for one path, and disarms it when dropped.
struct AfterRename(PathBuf);

impl AfterRename {
    fn new(path: PathBuf) -> Self {
        storage::fail_after_rename::arm(&path);
        Self(path)
    }
}

impl Drop for AfterRename {
    fn drop(&mut self) {
        storage::fail_after_rename::disarm(&self.0);
    }
}

#[tokio::test]
async fn a_new_group_whose_save_failed_after_the_rename_is_a_kept_file() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let (group, events) = foreign_group(&identity(2), &identity(1), "Late sync", false);
    let path = rig.service.directory.join(format!("{group}.json"));
    {
        let _fault = AfterRename::new(path.clone());
        // The file replaced its old content, so the import counts as saved.
        import(&rig, group, &events).await.unwrap();
    }
    assert!(path.exists());
    assert!(rig.service.knows_group(group));
    assert_eq!(summary(&rig)["files"], 1);
    assert_eq!(summary(&rig)["reserved"], 0);
    // The place is counted: 15 more groups fill the limit and the 17th is refused. Before the fix
    // the place was given back and one group too many fitted.
    for index in 0..MAX_GROUP_FILES - 1 {
        rig.create(&format!("Group {index}")).await.unwrap();
    }
    assert!(rig.create("One too many").await.is_err());
    assert_eq!(summary(&rig)["files"], 16);
    // Nothing was reported as lost: the group lists and shows.
    let shown = rig
        .call(Some(group), Operation::Show { start: 0 })
        .await
        .unwrap();
    assert_eq!(shown["members"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_write_to_an_existing_group_that_failed_after_the_rename_is_saved() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let group = rig.create("Team").await.unwrap();
    let path = rig.service.directory.join(format!("{group}.json"));
    let event = {
        let _fault = AfterRename::new(path.clone());
        rig.write(
            group,
            EventBody::Add {
                identity: identity(3).public_key(),
                replaces: None,
                label: "new".into(),
            },
        )
        .await
        .unwrap()
    };
    // The memory and the file agree: a restart holds the event too.
    let rig = restarted(rig, &dir);
    let exported = rig
        .call(Some(group), Operation::Export { start: 0 })
        .await
        .unwrap();
    assert!(exported["events"].as_array().unwrap().iter().any(|wire| {
        let raw = hex::decode(wire.as_str().unwrap()).unwrap();
        hex::encode(Event::decode(&raw).unwrap().id()) == event
    }));
}

#[tokio::test]
async fn replacement_approval_tracks_the_group_save_across_restart() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let group = rig.create("Team").await.unwrap();
    let old = identity(2);
    let new = identity(3);
    rig.write(
        group,
        EventBody::Add {
            identity: old.public_key(),
            replaces: None,
            label: String::new(),
        },
    )
    .await
    .unwrap();
    let replace = || Operation::Replace {
        old: old.id(),
        new: new.public_key(),
    };
    let path = rig.service.directory.join(format!("{group}.json"));
    let before = std::fs::read(&path).unwrap();
    let temporary = storage::temporary_path(&path, rig.owner.id());
    std::fs::create_dir(&temporary).unwrap();
    assert!(rig.call(Some(group), replace()).await.is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(rig.service.admission.decisions(group).is_empty());
    std::fs::remove_dir(&temporary).unwrap();

    let rig = restarted(rig, &dir);
    assert!(rig.service.admission.decisions(group).is_empty());
    {
        let _fault = AfterRename::new(path.clone());
        rig.call(Some(group), replace()).await.unwrap();
    }
    let rig = restarted(rig, &dir);
    let decisions = rig.service.admission.decisions(group);
    assert_eq!(decisions.len(), 1);
    let decision = &decisions[0];
    assert_eq!(decision.outcome, Outcome::Approved);
    let mut log = Group::open(&path, rig.owner.id(), group).unwrap();
    log.recompute(*group.as_bytes());
    keys::check_introduction(
        group,
        rig.owner.id(),
        &log,
        old.id(),
        new.id(),
        &decision.event,
    )
    .unwrap();
}

#[test]
fn replacement_approval_rollback_preserves_other_group_decisions() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let decision = |group| Decision {
        group: id_of([group; 32]),
        old: id_of([2; 32]),
        new: id_of([3; 32]),
        event: hex::encode([4; 32]),
        outcome: Outcome::Approved,
    };
    let admission = &rig.service.admission;
    let other = decision(5);
    // An unrelated write can complete while the group save is running.
    let result = admission.decide_then(decision(1), || {
        assert!(admission.write_lock_available());
        assert_eq!(admission.decisions(id_of([1; 32])), vec![decision(1)]);
        admission.decide(other.clone())?;
        bail!("group save failed")
    });
    assert!(result.is_err());
    let reopened = restarted(rig, &dir);
    assert_eq!(*reopened.service.admission.all_decisions(), vec![other]);
}

#[test]
fn a_store_write_that_failed_after_the_rename_is_kept_and_a_later_write_does_not_drop_it() {
    let dir = Dir::new();
    let owner = identity(1);
    let held = Arc::new(Mutex::new(HashSet::new()));
    let admission =
        Arc::new(Admission::open(&dir.control(), owner.id(), Arc::clone(&held)).unwrap());
    let path = store_file(&dir);
    let decision = |seed: u8, outcome| Decision {
        group: id_of([1; 32]),
        old: id_of([2; 32]),
        new: id_of([seed; 32]),
        event: hex::encode([4; 32]),
        outcome,
    };
    {
        let _fault = AfterRename::new(path.clone());
        // The rename happened, so the decision is saved and the memory follows the file.
        admission.decide(decision(3, Outcome::Approved)).unwrap();
        assert_eq!(admission.all_decisions().len(), 1);
        // A reservation commits the same way.
        let reservation = admission.reserve(id_of([8; 32]), Reserved::Create).unwrap();
        assert_eq!(admission.summary()["reserved"], 1);
        reservation.commit();
    }
    // The next write starts from what the file held: the first decision is still there.
    admission.decide(decision(5, Outcome::Rejected)).unwrap();
    let reopened = Admission::open(&dir.control(), owner.id(), held).unwrap();
    assert_eq!(reopened.all_decisions().len(), 2);
    assert_eq!(*reopened.all_decisions(), *admission.all_decisions());
}

#[test]
fn a_store_write_that_failed_before_the_rename_leaves_the_memory_as_the_file_is() {
    let dir = Dir::new();
    let owner = identity(1);
    let held = Arc::new(Mutex::new(HashSet::new()));
    let admission =
        Arc::new(Admission::open(&dir.control(), owner.id(), Arc::clone(&held)).unwrap());
    let decision = |seed: u8| Decision {
        group: id_of([1; 32]),
        old: id_of([2; 32]),
        new: id_of([seed; 32]),
        event: hex::encode([4; 32]),
        outcome: Outcome::Approved,
    };
    admission.decide(decision(3)).unwrap();
    let path = store_file(&dir);
    // The file changed behind the node's back (another decision), then a write fails before its
    // rename: the node reloads the file, so its memory is what the disk holds.
    let other = json!({
        "version": storage::version::ADMISSION, "owner": owner.id(), "reservations": {},
        "decisions": [decision(3), decision(6)],
    });
    storage::write_private_state(
        &path,
        owner.id(),
        &serde_json::to_vec(&other).unwrap(),
        STORE_BYTES_FOR_TESTS,
    )
    .unwrap();
    std::fs::create_dir(storage::temporary_path(&path, owner.id())).unwrap();
    assert!(admission.decide(decision(7)).is_err());
    assert_eq!(admission.all_decisions().len(), 2);
}

// ----- review fixes: file names -----------------------------------------------------------------

#[tokio::test]
async fn an_uppercase_file_name_is_not_a_group_file() {
    let dir = Dir::new();
    let owner = identity(1);
    let groups = storage::state_path(&dir.control(), ".groups").unwrap();
    storage::private_directory(&groups).unwrap();
    let upper = format!("{}.json", hex::encode([0xab_u8; 32]).to_uppercase());
    storage::write_private_state(&groups.join(&upper), owner.id(), b"damaged", STATE_BYTES)
        .unwrap();
    // Not held, not counted by the relay check, not listed and not an unreadable group.
    let counts = admission::saved_state(&dir.control(), &groups).unwrap();
    assert_eq!(counts.files, 0);
    let rig = rig(&dir);
    assert_eq!(summary(&rig)["files"], 0);
    assert!(!rig.service.knows_group(id_of([0xab; 32])));
    let page = rig
        .call(
            None,
            Operation::Keys {
                group: None,
                start: 0,
            },
        )
        .await
        .unwrap();
    assert_eq!(page["skipped"], 0);
    let listed = rig.call(None, Operation::List { start: 0 }).await.unwrap();
    assert!(listed["groups"].as_array().unwrap().is_empty());
    assert!(rig.names("group_state_unreadable").is_empty());
    assert!(
        rig.call(
            None,
            Operation::Keys {
                group: Some(id_of([0xab; 32])),
                start: 0,
            },
        )
        .await
        .is_err()
    );
    // The same name in lowercase is a group file.
    std::fs::remove_file(groups.join(&upper)).unwrap();
    let lower = format!("{}.json", hex::encode([0xab_u8; 32]));
    storage::write_private_state(&groups.join(&lower), owner.id(), b"damaged", STATE_BYTES)
        .unwrap();
    assert_eq!(
        admission::saved_state(&dir.control(), &groups)
            .unwrap()
            .files,
        1
    );
    assert!(
        Groups::new(&dir.control(), owner.id(), false)
            .unwrap()
            .knows_group(id_of([0xab; 32]))
    );
}

#[test]
fn a_decision_with_an_uppercase_event_id_makes_the_store_unreadable() {
    let dir = Dir::new();
    let owner = identity(1);
    let id = |seed: u8| hex::encode([seed; 32]);
    let store = |event: String| {
        serde_json::to_vec(&json!({
            "version":storage::version::ADMISSION, "owner":owner.id(), "reservations":{},
            "decisions":[{"group":id(1),"old":id(2),"new":id(3),"event":event,
                          "outcome":"approved"}],
        }))
        .unwrap()
    };
    let path = store_file(&dir);
    storage::write_private_state(
        &path,
        owner.id(),
        &store("AB".repeat(32)),
        STORE_BYTES_FOR_TESTS,
    )
    .unwrap();
    let error = Groups::new(&dir.control(), owner.id(), false)
        .err()
        .expect("an uppercase event ID is refused")
        .to_string();
    assert!(error.contains("invalid event"), "{error}");
    storage::write_private_state(
        &path,
        owner.id(),
        &store("ab".repeat(32)),
        STORE_BYTES_FOR_TESTS,
    )
    .unwrap();
    assert!(Groups::new(&dir.control(), owner.id(), false).is_ok());
}

// ----- review fixes: notices --------------------------------------------------------------------

#[tokio::test]
async fn a_replacement_the_owner_already_pinned_is_not_announced_as_pending() {
    let dir = Dir::new();
    let rig = rig(&dir);
    // The owner pinned the exact new identity before the admin wrote the replacement.
    let new = identity(4);
    rig.contacts
        .write()
        .unwrap()
        .insert(new.id(), new.public_key());
    let r = replacement(&rig, "Team", 3, 4).await;
    assert!(rig.names("key_changed_pending").is_empty());
    assert_eq!(keys(&rig).await[0]["state"], "verified");
    // A replacement nobody pinned still asks.
    let other = replacement(&rig, "Other", 5, 6).await;
    let asked = rig.names("key_changed_pending");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["event"], json!(other.event));
    let _ = r;
}

/// A group where the owner (the senior admin) promotes `identity(2)` and writes the replacement:
/// returns the replacement and the add event's ID bytes.
async fn contested_replacement(rig: &Rig) -> (Replacement, EventId) {
    let group = rig.create("Team").await.unwrap();
    let junior = identity(2);
    rig.write(
        group,
        EventBody::Add {
            identity: junior.public_key(),
            replaces: None,
            label: "junior".into(),
        },
    )
    .await
    .unwrap();
    rig.write(group, EventBody::Promote(junior.id()))
        .await
        .unwrap();
    let (old, new) = (identity(3), identity(4));
    rig.write(
        group,
        EventBody::Add {
            identity: old.public_key(),
            replaces: None,
            label: "old".into(),
        },
    )
    .await
    .unwrap();
    rig.write(group, EventBody::Remove(old.id())).await.unwrap();
    let event = rig
        .write(
            group,
            EventBody::Add {
                identity: new.public_key(),
                replaces: Some(old.id()),
                label: "new".into(),
            },
        )
        .await
        .unwrap();
    let mut id = [0_u8; 32];
    hex::decode_to_slice(&event, &mut id).unwrap();
    (
        Replacement {
            group,
            old,
            new,
            event,
        },
        id,
    )
}

fn current_rows(rows: &[Value]) -> Vec<&Value> {
    rows.iter().filter(|row| row["current"] == true).collect()
}

#[tokio::test]
async fn a_decided_add_that_is_reversed_and_restored_is_reported_once_and_never_re_asked() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let (r, add) = contested_replacement(&rig).await;
    let group_bytes = *r.group.as_bytes();
    decide(&rig, &r, false).await.unwrap();
    assert_eq!(rig.names("key_changed_pending").len(), 1);
    assert!(rig.names("key_decision_restored").is_empty());
    // A late event from the junior admin removes the replacement: the add leaves the log's
    // members, so the rejection has nothing to apply to for now.
    let junior_remove = Event::sign(
        &identity(2),
        group_bytes,
        &[add],
        EventBody::Remove(r.new.id()),
    )
    .unwrap();
    import(&rig, r.group, &[hex::encode(junior_remove.wire())])
        .await
        .unwrap();
    let rows = keys(&rig).await;
    assert!(current_rows(&rows).is_empty(), "{rows:?}");
    assert!(rig.names("key_decision_restored").is_empty());
    // The senior owner's concurrent removal of the junior admin wins the duel: the junior's
    // removal is void and the very same add is the current one again.
    let senior_remove = Event::sign(
        &identity(1),
        group_bytes,
        &[add],
        EventBody::Remove(identity(2).id()),
    )
    .unwrap();
    import(&rig, r.group, &[hex::encode(senior_remove.wire())])
        .await
        .unwrap();
    let rows = keys(&rig).await;
    let current = current_rows(&rows);
    assert_eq!(current.len(), 1, "{rows:?}");
    assert_eq!(current[0]["event"], json!(r.event));
    // The saved rejection applies again without a new question, and the owner is told once.
    assert_eq!(current[0]["state"], "rejected");
    let restored = rig.names("key_decision_restored");
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0]["event"], json!(r.event));
    assert_eq!(restored[0]["new"], json!(r.new.id()));
    assert_eq!(restored[0]["state"], "rejected");
    assert_eq!(rig.names("key_changed_pending").len(), 1);
    // Ingesting every held copy again repeats nothing.
    let exported = rig
        .call(Some(r.group), Operation::Export { start: 0 })
        .await
        .unwrap();
    let wires: Vec<String> = exported["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|wire| wire.as_str().unwrap().to_owned())
        .collect();
    for chunk in wires.chunks(3) {
        import(&rig, r.group, chunk).await.unwrap();
    }
    assert_eq!(rig.names("key_decision_restored").len(), 1);
    assert_eq!(rig.names("key_changed_pending").len(), 1);
    // A restart rebuilds the state without telling the owner again.
    let restarted = restarted(rig, &dir);
    assert_eq!(current_rows(&keys(&restarted).await).len(), 1);
    for chunk in wires.chunks(3) {
        import(&restarted, r.group, chunk).await.unwrap();
    }
    assert!(restarted.names("key_decision_restored").is_empty());
    assert!(restarted.names("key_changed_pending").is_empty());
}

// ----- review fixes: status and forget ----------------------------------------------------------

#[tokio::test]
async fn status_and_lookup_never_wait_for_the_store() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let r = replacement(&rig, "Team", 3, 4).await;
    decide(&rig, &r, true).await.unwrap();
    let contacts = rig.contacts.read().unwrap().clone();
    // A blocking thread holds the store's mutex across a file sync: status must not wait for it.
    let _store = rig.service.admission.hold_store();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let status = rig.service.status(rig.owner.id(), &contacts);
            let entries = rig.service.lookup(rig.owner.id(), r.new.id(), &contacts);
            sender.send((status, entries.len())).unwrap();
        });
        let (status, entries) = receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("status waited for the store's mutex");
        assert_eq!(status["keys"]["approved"], 1);
        assert_eq!(status["admission"]["files"], 1);
        assert_eq!(entries, 1);
    });
}

async fn forget(rig: &Rig, group: NodeId) -> Result<Value> {
    rig.service
        .forget(rig.owner.id(), group, || Ok(()))
        .await
        .map(|(value, ())| value)
}

#[tokio::test]
async fn forget_frees_a_place_and_removes_the_decisions() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let first = replacement(&rig, "Decided", 3, 4).await;
    decide(&rig, &first, true).await.unwrap();
    for index in 0..MAX_GROUP_FILES - 1 {
        rig.create(&format!("Group {index}")).await.unwrap();
    }
    assert!(rig.create("One too many").await.is_err());
    let other = rig.service.directory.join(format!("{}.json", first.group));
    assert!(other.exists());
    let forgotten = forget(&rig, first.group).await.unwrap();
    assert_eq!(forgotten["forgotten"], true);
    assert_eq!(forgotten["decisions_removed"], 1);
    assert_eq!(forgotten["files"], 15);
    // The file, the decisions and the place are gone; the memory and the lists agree.
    assert!(!other.exists());
    assert!(rig.service.admission.all_decisions().is_empty());
    assert!(!rig.service.knows_group(first.group));
    assert_eq!(summary(&rig)["files"], 15);
    assert!(keys(&rig).await.is_empty());
    let listed = rig.call(None, Operation::List { start: 0 }).await.unwrap();
    assert_eq!(listed["groups"].as_array().unwrap().len(), 15);
    assert!(
        rig.call(Some(first.group), Operation::Show { start: 0 })
            .await
            .is_err()
    );
    assert_eq!(
        rig.service.status(rig.owner.id(), &HashMap::new())["keys"]["groups_checked"],
        15
    );
    // The place can be used again, and a second forget finds nothing.
    rig.create("Fits now").await.unwrap();
    assert!(forget(&rig, first.group).await.is_err());
    let store: Value = serde_json::from_slice(&std::fs::read(store_file(&dir)).unwrap()).unwrap();
    assert_eq!(store["decisions"], json!([]));
    // A restart finds the same: 16 files, no decision.
    let again = Groups::new(&dir.control(), rig.owner.id(), false).unwrap();
    assert_eq!(again.held.lock().unwrap().len(), 16);
    assert!(again.admission.all_decisions().is_empty());
}

#[tokio::test]
async fn forget_is_refused_while_an_operation_on_that_group_is_running() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let group = rig.create("Busy").await.unwrap();
    let held = rig.service.hold_lock(group).await;
    let error = forget(&rig, group).await.unwrap_err().to_string();
    assert!(
        error.contains("operation on this group is running"),
        "{error}"
    );
    assert!(rig.service.directory.join(format!("{group}.json")).exists());
    assert_eq!(summary(&rig)["files"], 1);
    drop(held);
    forget(&rig, group).await.unwrap();
    assert_eq!(summary(&rig)["files"], 0);
}

#[tokio::test]
async fn forget_works_on_an_unreadable_file_and_on_decisions_left_by_a_crash() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let damaged = id_of([9; 32]);
    let path = rig.service.directory.join(format!("{damaged}.json"));
    storage::write_private_state(&path, rig.owner.id(), b"damaged", STATE_BYTES).unwrap();
    let r = replacement(&rig, "Team", 3, 4).await;
    decide(&rig, &r, false).await.unwrap();
    let rig = restarted(rig, &dir);
    assert_eq!(summary(&rig)["files"], 2);
    // An unreadable group file is a kept file like any other, and can be forgotten.
    forget(&rig, damaged).await.unwrap();
    assert!(!path.exists());
    // A crash after the file was removed and before the store was rewritten: only the decision
    // remains. The relay check sees it, and a second forget clears it.
    std::fs::remove_file(rig.service.directory.join(format!("{}.json", r.group))).unwrap();
    let rig = restarted(rig, &dir);
    let counts = admission::saved_state(&dir.control(), &rig.service.directory).unwrap();
    assert_eq!((counts.files, counts.decisions), (0, 1));
    let forgotten = forget(&rig, r.group).await.unwrap();
    assert_eq!(forgotten["decisions_removed"], 1);
    assert!(
        admission::saved_state(&dir.control(), &rig.service.directory)
            .unwrap()
            .is_empty()
    );
    assert!(forget(&rig, r.group).await.is_err());
}

#[tokio::test]
async fn forget_is_not_a_relay_refusal_and_reaches_no_other_operation() {
    let dir = Dir::new();
    let relay = rig_with(&dir, true);
    let error = forget(&relay, id_of([5; 32]))
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("unknown group"), "{error}");
    assert!(!error.contains("public_relay"), "{error}");
    // `Operation`, the only thing a network payload can become, has no forget variant, and the
    // service's `forget` is called from one place: the owner request in the node.
}

#[test]
fn a_group_file_being_replaced_is_never_read_as_unreadable() {
    let dir = Dir::new();
    let owner = identity(1);
    let folder = dir.0.join("groups");
    storage::private_directory(&folder).unwrap();
    let create = Event::sign(
        &owner,
        [0; 32],
        &[],
        EventBody::Create {
            name: "Replaced".into(),
            channel: "example.team".parse().unwrap(),
            creator_identity: owner.public_key(),
            nonce: [3; 16],
        },
    )
    .unwrap();
    let group = id_of(create.id());
    let mut log = Group::default();
    let now = Now {
        wall: None,
        start: Uuid::nil(),
        elapsed: 0,
    };
    log.intake(
        group,
        owner.id(),
        now,
        &serde_json::to_vec(&GroupEvents {
            group_id: group,
            events: vec![URL_SAFE_NO_PAD.encode(create.wire())],
        })
        .unwrap(),
    )
    .unwrap();
    log.recompute(*group.as_bytes());
    let path = folder.join(format!("{group}.json"));
    log.save(&path, owner.id(), group).unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        // One thread saves the same group again and again (each save is a new file by rename);
        // the other loads it into an empty memory again and again.
        scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                log.save(&path, owner.id(), group).unwrap();
            }
        });
        let mut failures = Vec::new();
        for round in 0..2000 {
            let known = KnownGroups::default();
            match fill_known(&folder, owner.id(), &known, group) {
                Ok(true) => {}
                other => failures.push(format!("round {round}: {other:?}")),
            }
        }
        // Stop the saving thread before anything can panic, or the scope would wait for it.
        stop.store(true, Ordering::Relaxed);
        assert!(failures.is_empty(), "{failures:?}");
    });
}

/// The page cutting of `group show` with a base that holds 24 replacements and enough report rows
/// to fill the first page. A real log needs about 130 rejected events for that, and resolving
/// them is too slow in a test, so the rows are made up: the shape is what matters here.
#[tokio::test]
async fn every_group_show_page_fits_the_control_frame_after_annotation() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let group = full_group(&rig, "Full", 10, 100).await;
    let shown = rig
        .call(Some(group), Operation::Show { start: 0 })
        .await
        .unwrap();
    // The real base, as `show` builds it, with the block fields not added yet.
    let mut unpaged = shown.clone();
    for member in unpaged["members"].as_array_mut().unwrap() {
        if let Some(key) = member.get_mut("key") {
            let fields = key.as_object_mut().unwrap();
            fields.remove("old_blocked");
            fields.remove("new_blocked");
        }
    }
    let rows: Vec<Value> = (0..400_u32)
        .map(|index| {
            json!({"event": hex::encode(Sha256::digest(index.to_be_bytes())),
                   "reason": "unauthorized", "report": "rejected_event"})
        })
        .collect();
    let base = unpaged.clone();
    let build = |start: usize| unpaged_for_test(base.clone(), rows.clone(), start);
    // Cut first, annotate afterwards (the old order): the first page grows past the frame.
    let mut old_order = finish_page(build(0), "reports").unwrap();
    assert!(
        !old_order["next_start"].is_null(),
        "the rows must fill a page"
    );
    annotate_blocks(&mut old_order, &|_: &NodeId| false);
    assert!(
        frame(&old_order) > crate::wire::MAX_FRAME_BYTES,
        "the old order should overflow, so this test can tell the orders apart"
    );
    // Annotate first, then cut: every page fits and no row is lost or repeated.
    let (mut start, mut seen) = (0, 0);
    loop {
        let mut value = build(start);
        skip_rows(&mut value, "reports");
        annotate_blocks(&mut value, &|_: &NodeId| false);
        let page = finish_page(value, "reports").unwrap();
        let bytes = frame(&page);
        assert!(
            bytes <= crate::wire::MAX_FRAME_BYTES,
            "page at {start} is {bytes} bytes"
        );
        assert!(
            page["members"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|member| member.get("key"))
                .all(|key| key["old_blocked"] == false && key["new_blocked"] == false)
        );
        seen += page["reports"].as_array().unwrap().len();
        match page["next_start"].as_u64() {
            Some(next) => start = usize::try_from(next).unwrap(),
            None => break,
        }
    }
    assert_eq!(seen, 400);
}

fn unpaged_for_test(mut base: Value, rows: Vec<Value>, start: usize) -> Value {
    base["reports"] = json!([]);
    unpaged(base, "reports", rows, start)
}

#[test]
fn invitation_admission_serializes_the_last_place_with_retained_and_unreadable_files() {
    let dir = Dir::new();
    let owner = identity(1).id();
    let groups = storage::state_path(&dir.control(), ".groups").unwrap();
    storage::private_directory(&groups).unwrap();
    for value in 1..MAX_GROUP_FILES {
        let id: NodeId = hex::encode([value as u8; 32]).parse().unwrap();
        // A retained file counts without being opened, including an unreadable one.
        std::fs::write(groups.join(format!("{id}.json")), b"unreadable").unwrap();
    }
    let service = Groups::new(&dir.control(), owner, false).unwrap();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let a = scope.spawn(|| {
            barrier.wait();
            service.admission.reserve_invitation(
                hex::encode([60; 32]).parse().unwrap(),
                Uuid::new_v4(),
                false,
                0,
            )
        });
        let b = scope.spawn(|| {
            barrier.wait();
            service
                .admission
                .reserve(hex::encode([61; 32]).parse().unwrap(), Reserved::Ingest)
        });
        let a = a.join().unwrap();
        let b = b.join().unwrap();
        assert_ne!(a.is_ok(), b.is_ok());
    });
    // A kept group may have several open invitations of its own (E-74), up to its share.
    let existing: NodeId = hex::encode([1; 32]).parse().unwrap();
    for _ in 0..MAX_GROUP_INVITATIONS {
        service
            .admission
            .reserve_invitation(existing, Uuid::new_v4(), true, 0)
            .unwrap();
    }
    assert!(
        service
            .admission
            .reserve_invitation(existing, Uuid::new_v4(), true, 0)
            .is_err()
    );
}

/// E-74: a group's first open invitation keeps the old layout; each further one is an optional
/// store entry, written only while it exists, released or closed by its own offer, and counted
/// toward the node's eight.
#[test]
fn further_invitations_of_a_group_are_optional_entries_counted_and_released_by_offer() {
    let dir = Dir::new();
    let id = |index: usize| hex::encode([index as u8; 32]).parse::<NodeId>().unwrap();
    let owner = identity(1).id();
    let held = Arc::new(Mutex::new(HashSet::from([id(1), id(2)])));
    let admission = Admission::open(&dir.control(), owner, Arc::clone(&held)).unwrap();
    let path = store_path(&dir.control()).unwrap();
    let saved = || serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap();
    let offers: Vec<Uuid> = (0..MAX_GROUP_INVITATIONS).map(|_| Uuid::new_v4()).collect();

    // One open invitation writes the store exactly as an older node does.
    admission
        .reserve_invitation(id(1), offers[0], true, 0)
        .unwrap();
    assert!(saved().get("more_invitations").is_none(), "{}", saved());
    assert!(!admission.is_further_invitation(id(1), offers[0]));

    // The further ones are entries of their own, and each counts as a pending invitation.
    for offer in &offers[1..] {
        admission
            .reserve_invitation(id(1), *offer, true, 0)
            .unwrap();
        assert!(admission.is_further_invitation(id(1), *offer));
    }
    assert_eq!(
        saved()["more_invitations"].as_array().unwrap().len(),
        MAX_GROUP_INVITATIONS - 1
    );
    assert_eq!(
        used(&admission.capacity(), "pending_invitations"),
        MAX_GROUP_INVITATIONS as u64
    );
    assert_eq!(admission.invitation_groups(), vec![id(1)]);
    let error = admission
        .reserve_invitation(id(1), Uuid::new_v4(), true, 0)
        .unwrap_err();
    assert!(error.to_string().contains("open invitations"), "{error}");
    // Nor can the group be forgotten while any of them is open.
    assert!(admission.holds_invitation(id(1)) && admission.has_marks(id(1)));
    assert!(admission.forget(id(1)).is_err());

    // The node's eight count them all: another group fills the rest, then nothing more fits.
    for _ in MAX_GROUP_INVITATIONS..MAX_INVITATIONS {
        admission
            .reserve_invitation(id(2), Uuid::new_v4(), true, 0)
            .unwrap_or_else(|error| panic!("{error}"));
    }
    let error = admission
        .reserve_invitation(id(50), Uuid::new_v4(), false, 0)
        .unwrap_err();
    assert!(
        error.to_string().contains("pending invitation limit"),
        "{error}"
    );

    // Closing the first one frees the group's entry; the further ones stay further, and the
    // next new invitation takes the free entry.
    admission
        .close_invitation(
            ClosedInvitation {
                group: id(1),
                offer: offers[0],
                expires_ms: 9,
                peer: None,
                decline_unsent: false,
            },
            1,
        )
        .unwrap();
    assert_eq!(admission.invitation_groups(), vec![id(2)]);
    assert!(admission.holds_invitation(id(1)));
    let next = Uuid::new_v4();
    admission.reserve_invitation(id(1), next, true, 0).unwrap();
    assert!(!admission.is_further_invitation(id(1), next));
    assert!(admission.invitation_groups().contains(&id(1)));

    // A further one is released by its own offer and leaves the group's entry alone.
    admission.release_invitation(id(1), offers[1]).unwrap();
    assert!(!admission.is_further_invitation(id(1), offers[1]));
    assert!(admission.invitation_groups().contains(&id(1)));

    // All of it survives a restart.
    drop(admission);
    let admission = Admission::open(&dir.control(), owner, held).unwrap();
    assert_eq!(
        admission.further_invitations().len(),
        MAX_GROUP_INVITATIONS - 2 + (MAX_INVITATIONS - MAX_GROUP_INVITATIONS - 1)
    );
    assert_eq!(
        used(&admission.capacity(), "pending_invitations"),
        MAX_INVITATIONS as u64 - 1
    );
    for offer in &offers[2..] {
        admission.release_invitation(id(1), *offer).unwrap();
    }
    admission.release_first_invitation(id(1)).unwrap();
    assert!(!admission.holds_invitation(id(1)));
    assert_eq!(admission.forget(id(1)).unwrap(), 0);
}

/// E-74: a store with further invitations is checked like the rest of it: a repeated entry or
/// more than a group's share stops the node instead of being trusted.
#[test]
fn a_store_with_a_repeated_or_excess_further_invitation_is_refused() {
    let dir = Dir::new();
    let owner = identity(1).id();
    let group = id_of([1; 32]);
    let held = || Arc::new(Mutex::new(HashSet::from([group])));
    let admission = Admission::open(&dir.control(), owner, held()).unwrap();
    for _ in 0..3 {
        admission
            .reserve_invitation(group, Uuid::new_v4(), true, 0)
            .unwrap();
    }
    drop(admission);
    let path = store_path(&dir.control()).unwrap();
    let good = std::fs::read(&path).unwrap();
    let rewrite = |change: &dyn Fn(&mut Value)| {
        let mut value: Value = serde_json::from_slice(&good).unwrap();
        change(&mut value);
        storage::write_private_state(&path, owner, &serde_json::to_vec(&value).unwrap(), 1 << 24)
            .unwrap();
    };
    rewrite(&|value| {
        let first = value["more_invitations"][0].clone();
        value["more_invitations"][1] = first;
    });
    assert!(Admission::open(&dir.control(), owner, held()).is_err());
    rewrite(&|value| {
        for _ in 0..MAX_GROUP_INVITATIONS {
            value["more_invitations"]
                .as_array_mut()
                .unwrap()
                .push(json!({"group": group, "offer": Uuid::new_v4()}));
        }
    });
    assert!(Admission::open(&dir.control(), owner, held()).is_err());
    rewrite(&|_| {});
    assert!(Admission::open(&dir.control(), owner, held()).is_ok());
}

#[test]
fn invitation_cap_counts_inbound_and_outbound_in_the_same_store() {
    let dir = Dir::new();
    let id = |index: usize| hex::encode([index as u8; 32]).parse::<NodeId>().unwrap();
    let held = Arc::new(Mutex::new(HashSet::from([id(1)])));
    let admission = Admission::open(&dir.control(), identity(1).id(), held).unwrap();
    admission
        .reserve_invitation(id(1), Uuid::new_v4(), true, 5)
        .unwrap();
    for index in 2..=MAX_INVITATIONS {
        admission
            .reserve_invitation(id(index), Uuid::new_v4(), false, 0)
            .unwrap();
    }
    assert!(
        admission
            .reserve_invitation(id(MAX_INVITATIONS + 1), Uuid::new_v4(), false, 10)
            .is_err()
    );
    assert_eq!(admission.invitation_groups().len(), MAX_INVITATIONS);
    assert_eq!(admission.invitation_clock_floor(), 5);
    admission.release_first_invitation(id(1)).unwrap();
    admission
        .reserve_invitation(id(MAX_INVITATIONS + 1), Uuid::new_v4(), false, 0)
        .unwrap();
}

// ----- step 5: status counters -------------------------------------------------------------------

fn used(capacity: &Value, row: &str) -> u64 {
    capacity[row]["used"].as_u64().unwrap()
}

#[test]
fn capacity_counts_each_group_id_once_and_shows_real_use_over_the_limit() {
    let dir = Dir::new();
    let owner = identity(1);
    let held = Arc::new(Mutex::new(
        (1..=3_u8)
            .map(|seed| id_of([seed; 32]))
            .collect::<HashSet<_>>(),
    ));
    let admission =
        Arc::new(Admission::open(&dir.control(), owner.id(), Arc::clone(&held)).unwrap());
    let capacity = admission.capacity();
    assert_eq!(capacity["group_places"], json!({"used": 3, "limit": 16}));
    assert_eq!(
        capacity["pending_invitations"],
        json!({"used": 0, "limit": 8})
    );
    assert_eq!(
        capacity["closed_invitations"],
        json!({"used": 0, "limit": MAX_CLOSED_INVITATIONS})
    );
    // An outbound invitation for a group already held takes no second place.
    admission
        .reserve_invitation(id_of([1; 32]), Uuid::new_v4(), true, 10)
        .unwrap();
    let capacity = admission.capacity();
    assert_eq!(used(&capacity, "group_places"), 3);
    assert_eq!(used(&capacity, "pending_invitations"), 1);
    // An inbound invitation for an unknown group reserves one place of its own.
    admission
        .reserve_invitation(id_of([50; 32]), Uuid::new_v4(), false, 10)
        .unwrap();
    let capacity = admission.capacity();
    assert_eq!(used(&capacity, "group_places"), 4);
    assert_eq!(used(&capacity, "pending_invitations"), 2);
    // A place held by an operation in flight counts, and counts once when the file lands.
    let flight = admission
        .reserve(id_of([60; 32]), Reserved::Create)
        .unwrap();
    assert_eq!(used(&admission.capacity(), "group_places"), 5);
    held.lock().unwrap().insert(id_of([60; 32]));
    flight.commit();
    assert_eq!(used(&admission.capacity(), "group_places"), 5);
    // Closing an invitation frees its place and moves it to the closed list.
    admission
        .close_invitation(
            ClosedInvitation {
                group: id_of([50; 32]),
                offer: Uuid::new_v4(),
                expires_ms: 99,
                peer: None,
                decline_unsent: false,
            },
            11,
        )
        .unwrap();
    let capacity = admission.capacity();
    assert_eq!(used(&capacity, "group_places"), 4);
    assert_eq!(used(&capacity, "pending_invitations"), 1);
    assert_eq!(used(&capacity, "closed_invitations"), 1);
    // Files from an older, uncapped node show their real number, not the limit.
    for seed in 70..83_u8 {
        held.lock().unwrap().insert(id_of([seed; 32]));
    }
    assert_eq!(used(&admission.capacity(), "group_places"), 17);
    // The counters survive a restart.
    drop(admission);
    let admission = Admission::open(&dir.control(), owner.id(), held).unwrap();
    let capacity = admission.capacity();
    assert_eq!(used(&capacity, "pending_invitations"), 1);
    assert_eq!(used(&capacity, "closed_invitations"), 1);
}

#[test]
fn closed_invitations_keep_128_per_contact_and_evict_unsent_declines_last() {
    let marker = |group, expires_ms, peer, decline_unsent| ClosedInvitation {
        group,
        offer: Uuid::new_v4(),
        expires_ms,
        peer: Some(peer),
        decline_unsent,
    };
    let dir = Dir::new();
    let owner = identity(1);
    let held = Arc::new(Mutex::new(HashSet::new()));
    let admission = Admission::open(&dir.control(), owner.id(), Arc::clone(&held)).unwrap();
    let group = id_of([1; 32]);
    let contact = identity(2).id();
    let other = identity(3).id();
    let older_other = marker(group, 500, other, false);
    admission.close_invitation(older_other, 1).unwrap();
    let mut offers = Vec::new();
    for index in 0..MAX_CLOSED_INVITATIONS_PER_CONTACT as u64 {
        let row = marker(group, 1_000 + index, contact, false);
        offers.push(row.offer);
        assert!(admission.close_invitation(row, 1).unwrap().is_none());
    }
    let extra = marker(group, 10_000, contact, false);
    let evicted = admission.close_invitation(extra, 1).unwrap().unwrap();
    assert_eq!(evicted.offer, offers[0]);
    assert_eq!(evicted.peer, Some(contact));
    assert_eq!(
        admission
            .closed_invitations()
            .iter()
            .filter(|row| row.peer == Some(contact))
            .count(),
        MAX_CLOSED_INVITATIONS_PER_CONTACT
    );
    assert!(
        admission
            .closed_invitations()
            .iter()
            .any(|row| row.offer == older_other.offer),
        "another contact's older record was evicted before the contact's own"
    );
    drop(admission);

    let dir = Dir::new();
    let admission = Admission::open(&dir.control(), owner.id(), Arc::clone(&held)).unwrap();
    let contact = identity(4).id();
    let unsent = marker(group, 100, contact, true);
    admission.close_invitation(unsent, 1).unwrap();
    for index in 1..MAX_CLOSED_INVITATIONS_PER_CONTACT as u64 {
        let row = marker(group, 100 + index, contact, false);
        assert!(admission.close_invitation(row, 1).unwrap().is_none());
    }
    let newest = marker(group, 10_000, contact, false);
    let evicted = admission.close_invitation(newest, 1).unwrap().unwrap();
    assert_eq!(evicted.expires_ms, 101);
    assert!(!evicted.decline_unsent);
    assert!(
        admission
            .closed_invitations()
            .iter()
            .any(|row| row.offer == unsent.offer && row.decline_unsent),
        "an unsent decline was evicted before settled records"
    );
}

#[tokio::test]
async fn key_counts_follow_the_owner_decisions_and_count_each_replacement_once() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let (first, second) = (
        replacement(&rig, "One", 3, 4).await,
        replacement(&rig, "Two", 5, 6).await,
    );
    let status = |rig: &Rig| {
        // Memory is filled by the operations above; the status reads it with no file access.
        rig.service.network_status(
            rig.owner.id(),
            &rig.contacts.read().unwrap(),
            &ExchangeView::default(),
        )
    };
    let network = status(&rig);
    assert_eq!(network["groups_checked"], 2);
    assert_eq!(network["keys"]["pending"], 2, "{network}");
    assert_eq!(network["keys"]["approved"], 0);
    decide(&rig, &first, true).await.unwrap();
    decide(&rig, &second, false).await.unwrap();
    let network = status(&rig);
    assert_eq!(network["keys"]["pending"], 0, "{network}");
    assert_eq!(network["keys"]["approved"], 1, "{network}");
    assert_eq!(network["keys"]["rejected"], 1, "{network}");
    // Each replacement is one count, whatever the number of copies or exchanges.
    assert_eq!(network["keys"]["verified"], 0);
    // A pinned replacement identity counts as verified, not pending.
    let third = replacement(&rig, "Three", 7, 8).await;
    rig.contacts
        .write()
        .unwrap()
        .insert(third.new.id(), third.new.public_key());
    let network = status(&rig);
    assert_eq!(network["keys"]["verified"], 1, "{network}");
    assert_eq!(network["keys"]["pending"], 0, "{network}");
    assert!(serde_json::to_vec(&network).unwrap().len() < 1024);
}
