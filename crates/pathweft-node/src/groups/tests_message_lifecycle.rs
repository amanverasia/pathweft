//! E-7 group messages, build step 2: the message store inside the group lifecycle (GM-R12):
//! the 16-group count, `forget`, startup reconciliation, the public-relay refusal and the
//! locked entry points.

use super::admission::MAX_GROUP_FILES;
use super::messages::{EntryKind, Intake, Limits, Refusal, Sent, StoredKind};
use super::*;
use pathweft_core::group::GroupMessage;
use std::os::unix::fs::PermissionsExt;

fn identity(seed: u8) -> Identity {
    Identity::from_seed([seed; 32]).unwrap()
}

fn group_id(label: &[u8]) -> NodeId {
    hex::encode(Sha256::digest(label)).parse().unwrap()
}

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("pw-msglife-{}", Uuid::new_v4()));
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

struct Rig {
    service: Groups,
    owner: Arc<Identity>,
    contacts: Contacts,
    lock: Arc<std::fs::File>,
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
        lock,
    }
}

fn rig(dir: &Dir) -> Rig {
    rig_with(dir, false)
}

impl Rig {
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

    async fn add_member(&self, group: NodeId) {
        self.call(
            Some(group),
            Operation::Write(EventBody::Add {
                identity: identity(2).public_key(),
                replaces: None,
                label: "peer".into(),
            }),
        )
        .await
        .unwrap();
    }

    async fn send(&self, group: NodeId, text: &str) -> Result<Sent> {
        self.service
            .message_send(Arc::clone(&self.owner), group, text.into())
            .await
    }

    fn restarted(&self, dir: &Dir) -> Rig {
        let mut service = Groups::new(&dir.control(), self.owner.id(), false).unwrap();
        service.bind_state_lock(&self.lock);
        Rig {
            service,
            owner: Arc::clone(&self.owner),
            contacts: Arc::clone(&self.contacts),
            lock: Arc::clone(&self.lock),
        }
    }

    fn store_file(&self, group: NodeId) -> PathBuf {
        self.service
            .messages_directory
            .join(messages::file_name(group))
    }

    fn membership_file(&self, group: NodeId) -> PathBuf {
        self.service.directory.join(format!("{group}.json"))
    }

    /// A message store file for a group that has no membership file (found by name only).
    fn orphan_store(&self, group: NodeId) {
        storage::private_directory(&self.service.messages_directory).unwrap();
        storage::write_private_state(
            &self.store_file(group),
            self.owner.id(),
            b"{}",
            messages::MAX_STORE_BYTES,
        )
        .unwrap();
    }
}

fn saved(sent: Sent) -> messages::Saved {
    match sent {
        Sent::Saved(saved) => saved,
        other => panic!("expected a saved send, got {other:?}"),
    }
}

#[tokio::test]
async fn a_send_goes_through_the_group_locks_and_leaves_the_membership_file_alone() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let group = rig.create("Team").await.unwrap();
    let membership_before = std::fs::read(rig.membership_file(group)).unwrap();
    let directory_before = std::fs::read_dir(&rig.service.directory).unwrap().count();

    let first = saved(rig.send(group, "hello").await.unwrap());
    let second = saved(rig.send(group, "again").await.unwrap());
    assert_eq!((first.seq, second.seq), (1, 2));

    // GM-R12: the membership file and the groups folder are exactly as they were.
    assert_eq!(
        std::fs::read(rig.membership_file(group)).unwrap(),
        membership_before
    );
    assert_eq!(
        std::fs::read_dir(&rig.service.directory).unwrap().count(),
        directory_before
    );
    // The store is a private file in its own private folder.
    let store = rig.store_file(group);
    assert_eq!(
        std::fs::metadata(&store).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(&rig.service.messages_directory)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert!(
        !std::fs::read(&store)
            .unwrap()
            .windows(5)
            .any(|w| w == b"hello")
    );

    let entries = rig
        .service
        .message_entries(Arc::clone(&rig.owner), group)
        .await
        .unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|entry| entry.kind == EntryKind::Message));
    assert_eq!(entries[0].text.as_deref(), Some("hello"));
    // A later start reads the same store.
    let again = rig.restarted(&dir);
    assert_eq!(
        again
            .service
            .message_entries(Arc::clone(&again.owner), group)
            .await
            .unwrap(),
        entries
    );
    assert_eq!(saved(again.send(group, "third").await.unwrap()).seq, 3);
    // Nothing to expire yet.
    assert_eq!(
        again
            .service
            .message_expire(Arc::clone(&again.owner), group)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn an_unknown_group_or_a_missing_membership_file_is_an_error_that_writes_nothing() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let unknown = group_id(b"never created");
    let error = rig.send(unknown, "x").await.unwrap_err();
    assert!(error.to_string().contains("unknown group"), "{error}");
    assert!(!rig.service.messages_directory.exists());
    // A store with no membership file holds a place but cannot be written to.
    rig.orphan_store(unknown);
    let rig = rig.restarted(&dir);
    let error = rig.send(unknown, "x").await.unwrap_err();
    assert!(error.to_string().contains("no membership file"), "{error}");
}

#[tokio::test]
async fn concurrent_sends_take_distinct_sequence_numbers() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let group = rig.create("Busy").await.unwrap();
    let sends = (0..6).map(|index| {
        let rig = &rig;
        async move { saved(rig.send(group, &format!("message {index}")).await.unwrap()) }
    });
    let mut seqs: Vec<u64> = futures_util_join(sends)
        .await
        .iter()
        .map(|s| s.seq)
        .collect();
    seqs.sort_unstable();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6]);
    let entries = rig
        .service
        .message_entries(Arc::clone(&rig.owner), group)
        .await
        .unwrap();
    assert_eq!(entries.len(), 6);
}

/// Run futures together on the current task, in order of completion.
async fn futures_util_join<F, T>(futures: impl IntoIterator<Item = F>) -> Vec<T>
where
    F: std::future::Future<Output = T>,
{
    let mut done = Vec::new();
    let mut pending: Vec<std::pin::Pin<Box<F>>> = futures.into_iter().map(Box::pin).collect();
    std::future::poll_fn(|cx| {
        pending.retain_mut(|future| match future.as_mut().poll(cx) {
            std::task::Poll::Ready(value) => {
                done.push(value);
                false
            }
            std::task::Poll::Pending => true,
        });
        if pending.is_empty() {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    done
}

#[tokio::test]
async fn a_store_without_a_membership_file_counts_in_the_sixteen_group_limit() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let orphan = group_id(b"orphan store");
    rig.orphan_store(orphan);
    let rig = rig.restarted(&dir);
    assert_eq!(rig.service.held.lock().unwrap().len(), 1);
    for index in 0..MAX_GROUP_FILES - 1 {
        rig.create(&format!("Group {index}")).await.unwrap();
    }
    assert!(
        rig.create("Over").await.is_err(),
        "the orphan holds a place"
    );
    // Forgetting the orphan (no membership file at all) frees the place.
    let (row, ()) = rig
        .service
        .forget(rig.owner.id(), orphan, || Ok(()))
        .await
        .unwrap();
    assert_eq!(row["files"], MAX_GROUP_FILES - 1);
    assert!(!rig.store_file(orphan).exists());
    rig.create("Fits now").await.unwrap();
    // A second forget of the same group finds nothing.
    let error = rig
        .service
        .forget(rig.owner.id(), orphan, || Ok(()))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("unknown group"), "{error}");
}

#[tokio::test]
async fn forget_removes_the_message_store_with_the_group() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let group = rig.create("Forgettable").await.unwrap();
    let other = rig.create("Kept").await.unwrap();
    saved(rig.send(group, "to be forgotten").await.unwrap());
    saved(rig.send(other, "to be kept").await.unwrap());
    assert!(rig.store_file(group).exists());
    rig.service
        .forget(rig.owner.id(), group, || Ok(()))
        .await
        .unwrap();
    assert!(!rig.store_file(group).exists());
    assert!(!rig.membership_file(group).exists());
    assert!(
        rig.store_file(other).exists(),
        "another group's store stays"
    );
    // A forgotten group takes no more messages and a restart does not bring the store back.
    let error = rig.send(group, "x").await.unwrap_err();
    assert!(error.to_string().contains("unknown group"), "{error}");
    let again = rig.restarted(&dir);
    assert_eq!(again.service.held.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_public_relay_refuses_every_message_operation_and_counts_the_stores() {
    let dir = Dir::new();
    let personal = rig(&dir);
    let group = personal.create("Before the relay").await.unwrap();
    saved(personal.send(group, "kept").await.unwrap());
    assert_eq!(saved_stores(&dir.control()).unwrap(), 1);
    let kept = std::fs::read(personal.store_file(group)).unwrap();
    drop(personal);

    let relay = rig_with(&dir, true);
    let identity = Arc::clone(&relay.owner);
    let refused = |error: anyhow::Error| error.to_string().contains("public_relay");
    assert!(refused(relay.send(group, "x").await.unwrap_err()));
    assert!(refused(
        relay
            .service
            .message_retract(Arc::clone(&identity), group, [3; 32])
            .await
            .unwrap_err()
    ));
    assert!(refused(
        relay
            .service
            .message_intake(Arc::clone(&identity), group, vec![1, 2, 3], |_| false)
            .await
            .unwrap_err()
    ));
    assert!(refused(
        relay
            .service
            .message_intake_stub(Arc::clone(&identity), group, vec![1], vec![2], |_| false)
            .await
            .unwrap_err()
    ));
    assert!(refused(
        relay
            .service
            .message_entries(Arc::clone(&identity), group)
            .await
            .unwrap_err()
    ));
    assert!(refused(
        relay
            .service
            .message_served(Arc::clone(&identity), group, [3; 32])
            .await
            .unwrap_err()
    ));
    assert!(refused(
        relay
            .service
            .message_expire(Arc::clone(&identity), group)
            .await
            .unwrap_err()
    ));
    // The refusal changed nothing, and the start check still sees the store.
    assert_eq!(std::fs::read(relay.store_file(group)).unwrap(), kept);
    assert_eq!(saved_stores(&dir.control()).unwrap(), 1);
}

#[tokio::test]
async fn saved_stores_counts_only_group_named_files() {
    let dir = Dir::new();
    let rig = rig(&dir);
    assert_eq!(saved_stores(&dir.control()).unwrap(), 0);
    rig.orphan_store(group_id(b"one"));
    rig.orphan_store(group_id(b"two"));
    std::fs::write(rig.service.messages_directory.join("notes.txt"), b"x").unwrap();
    assert_eq!(saved_stores(&dir.control()).unwrap(), 2);
}

#[tokio::test]
async fn reconcile_discards_message_store_temporaries_and_never_touches_a_store() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let group = rig.create("Interrupted").await.unwrap();
    saved(rig.send(group, "whole").await.unwrap());
    let store = rig.store_file(group);
    let whole = std::fs::read(&store).unwrap();
    let temporary = storage::temporary_path(&store, rig.owner.id());
    std::fs::write(&temporary, b"half a write").unwrap();
    std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600)).unwrap();
    // Someone else's temporary file is left alone.
    let foreign = storage::temporary_path(&store, identity(9).id());
    std::fs::write(&foreign, b"not ours").unwrap();
    std::fs::set_permissions(&foreign, std::fs::Permissions::from_mode(0o600)).unwrap();

    let rig = rig.restarted(&dir);
    rig.service.reconcile().unwrap();
    assert!(!temporary.exists());
    assert!(foreign.exists());
    assert_eq!(std::fs::read(&store).unwrap(), whole);
    assert_eq!(
        rig.service
            .message_entries(Arc::clone(&rig.owner), group)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn an_item_from_a_peer_is_taken_in_through_the_group_and_a_blocked_author_is_hidden() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let group = rig.create("With a peer").await.unwrap();
    rig.add_member(group).await;
    // The owner's own message names the group's current tips; the peer cites the same ones.
    let own = saved(rig.send(group, "from me").await.unwrap());
    let tips = GroupMessage::decode(&own.wire, *group.as_bytes())
        .unwrap()
        .signed()
        .header()
        .log_tips
        .clone();
    let peer = identity(2);
    let visible =
        GroupMessage::sign(&peer, *group.as_bytes(), 1, &[], &tips, [1; 16], "hi").unwrap();
    let hidden =
        GroupMessage::sign(&peer, *group.as_bytes(), 2, &[], &tips, [2; 16], "shh").unwrap();

    let outcome = rig
        .service
        .message_intake(
            Arc::clone(&rig.owner),
            group,
            visible.wire().to_vec(),
            |_| false,
        )
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        Intake::Stored(stored) if stored.kind == StoredKind::Message
    ));
    let blocked_id = peer.id();
    let outcome = rig
        .service
        .message_intake(
            Arc::clone(&rig.owner),
            group,
            hidden.wire().to_vec(),
            move |author| *author == blocked_id,
        )
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        Intake::Stored(stored) if stored.kind == StoredKind::Hidden
    ));
    // Garbage names no author, so nothing is asked of the block list, and it is refused.
    let outcome = rig
        .service
        .message_intake(Arc::clone(&rig.owner), group, vec![0; 5], |_| {
            panic!("the block list is not asked about an unreadable item")
        })
        .await
        .unwrap();
    assert!(matches!(outcome, Intake::Refused(Refusal::Malformed(_))));

    let entries = rig
        .service
        .message_entries(Arc::clone(&rig.owner), group)
        .await
        .unwrap();
    assert_eq!(entries.len(), 3);
    let kinds: Vec<_> = entries.iter().map(|entry| entry.kind).collect();
    assert_eq!(
        kinds,
        [EntryKind::Message, EntryKind::Message, EntryKind::Hidden]
    );
    assert_eq!(entries[2].text, None);
    // What catch-up may serve.
    let served = rig
        .service
        .message_served(Arc::clone(&rig.owner), group, visible.id())
        .await
        .unwrap();
    assert!(served.is_some());
    let served = rig
        .service
        .message_served(Arc::clone(&rig.owner), group, hidden.id())
        .await
        .unwrap();
    assert_eq!(served, None);
}

#[tokio::test]
async fn smaller_limits_apply_through_the_group() {
    let dir = Dir::new();
    let mut rig = rig(&dir);
    let group = rig.create("Small").await.unwrap();
    rig.service.set_message_limits(Limits {
        messages: 2,
        ..Limits::default()
    });
    for text in ["one", "two", "three"] {
        saved(rig.send(group, text).await.unwrap());
    }
    let entries = rig
        .service
        .message_entries(Arc::clone(&rig.owner), group)
        .await
        .unwrap();
    assert_eq!(
        entries
            .iter()
            .filter_map(|entry| entry.text.as_deref())
            .collect::<Vec<_>>(),
        ["two", "three"]
    );
}

#[test]
fn the_clock_floor_and_the_start_grace_decide_what_the_store_may_trust() {
    use std::time::Duration;
    let floor = crate::sessions::CLOCK_SET_MS;
    let grace = crate::inbox::APP_EXPIRY_START_GRACE;
    assert_eq!(grace, Duration::from_secs(24 * 60 * 60));
    let clock = messages_api::clock_from(Some(floor - 1), grace);
    assert_eq!(clock.wall, None, "a clock below the floor is unset");
    assert!(clock.grace_over);
    assert_eq!(messages_api::clock_from(None, grace).wall, None);
    let clock = messages_api::clock_from(Some(floor), grace - Duration::from_millis(1));
    assert_eq!(clock.wall, Some(floor));
    assert!(
        !clock.grace_over,
        "inside the first 24 hours of running time"
    );
    assert!(messages_api::clock_from(Some(floor), grace).grace_over);
}

#[tokio::test]
async fn forgetting_a_group_that_never_had_a_store_works_while_another_group_has_one() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let with_store = rig.create("Talkative").await.unwrap();
    let without = rig.create("Quiet").await.unwrap();
    saved(rig.send(with_store, "hello").await.unwrap());
    assert!(rig.service.messages_directory.exists());
    assert!(!rig.store_file(without).exists());
    let (row, ()) = rig
        .service
        .forget(rig.owner.id(), without, || Ok(()))
        .await
        .unwrap();
    assert_eq!(row["files"], 1);
    assert!(!rig.membership_file(without).exists());
    assert!(rig.store_file(with_store).exists());
}

#[tokio::test]
async fn forgetting_a_group_keeps_a_note_of_the_last_message_number_and_a_rejoin_numbers_above_it()
{
    let dir = Dir::new();
    let rig = rig(&dir);
    let group = rig.create("Rejoined").await.unwrap();
    rig.add_member(group).await;
    assert_eq!(saved(rig.send(group, "one").await.unwrap()).seq, 1);
    assert_eq!(saved(rig.send(group, "two").await.unwrap()).seq, 2);
    let exported = rig
        .call(Some(group), Operation::Export { start: 0 })
        .await
        .unwrap();
    let events: Vec<String> = serde_json::from_value(exported["events"].clone()).unwrap();
    rig.service
        .forget(rig.owner.id(), group, || Ok(()))
        .await
        .unwrap();
    assert_eq!(rig.service.admission.message_note(group), Some(2));
    // The note survives a restart.
    let again = rig.restarted(&dir);
    assert_eq!(again.service.admission.message_note(group), Some(2));
    // A re-join: the same history comes back from a member, and the first number is above the note.
    again
        .call(
            Some(group),
            Operation::Ingest {
                sender: identity(2).id(),
                events,
            },
        )
        .await
        .unwrap();
    assert_eq!(saved(again.send(group, "three").await.unwrap()).seq, 3);
}

#[tokio::test]
async fn message_notes_keep_the_newest_256_and_replace_a_groups_older_note() {
    let dir = Dir::new();
    let rig = rig(&dir);
    let admission = &rig.service.admission;
    for index in 0..(admission::MAX_MESSAGE_NOTES as u32 + 3) {
        let group = group_id(&index.to_be_bytes());
        // Forgetting a group that has no file only keeps its note when a number is given.
        admission
            .note_message_number(group, u64::from(index) + 1)
            .unwrap();
    }
    assert_eq!(admission.message_note(group_id(&0_u32.to_be_bytes())), None);
    assert_eq!(admission.message_note(group_id(&2_u32.to_be_bytes())), None);
    assert_eq!(
        admission.message_note(group_id(&3_u32.to_be_bytes())),
        Some(4)
    );
    let newest = admission::MAX_MESSAGE_NOTES as u32 + 2;
    admission
        .note_message_number(group_id(&3_u32.to_be_bytes()), 90)
        .unwrap();
    assert_eq!(
        admission.message_note(group_id(&3_u32.to_be_bytes())),
        Some(90)
    );
    assert_eq!(
        admission.message_note(group_id(&newest.to_be_bytes())),
        Some(u64::from(newest) + 1)
    );
    // A smaller number never lowers the note that is there.
    admission
        .note_message_number(group_id(&3_u32.to_be_bytes()), 5)
        .unwrap();
    assert_eq!(
        admission.message_note(group_id(&3_u32.to_be_bytes())),
        Some(90)
    );
}
