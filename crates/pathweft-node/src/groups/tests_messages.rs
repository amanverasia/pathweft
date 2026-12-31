//! Group message store tests (E-7 group messages, build step 2).
use super::*;
use pathweft_core::group::{
    Event, EventBody, EventId, GroupMessage, Header, HeaderBody, MAX_GROUP_TEXT_BYTES, Retract,
};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use uuid::Uuid;

const T0: u64 = crate::sessions::CLOCK_SET_MS + 1_000_000;
const DAY: u64 = 24 * 60 * 60 * 1000;

fn identity(seed: u8) -> Identity {
    Identity::from_seed([seed; 32]).unwrap()
}

fn node(seed: u8) -> NodeId {
    identity(seed).id()
}

fn id_of(bytes: EventId) -> NodeId {
    hex::encode(bytes).parse().unwrap()
}

fn prefix(event: &Event) -> LogTip {
    event.id()[..8].try_into().unwrap()
}

fn prefix_of(id: EventId) -> LogTip {
    id[..8].try_into().unwrap()
}

fn add_body(member: u8) -> EventBody {
    EventBody::Add {
        identity: identity(member).public_key(),
        replaces: None,
        label: format!("m{member}"),
    }
}

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("pw-msg-{}", Uuid::new_v4()));
        storage::private_directory(&path).unwrap();
        Self(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A group created by identity 1 (an admin) and the store of `me`.
struct World {
    me: Identity,
    log: Group,
    group: NodeId,
    _dir: Dir,
    path: PathBuf,
}

impl World {
    fn new() -> Self {
        Self::as_member(1)
    }

    fn as_member(seed: u8) -> Self {
        let creator = identity(1);
        let create = Event::sign(
            &creator,
            [0; 32],
            &[],
            EventBody::Create {
                name: "Test".into(),
                channel: "example.team".parse().unwrap(),
                creator_identity: creator.public_key(),
                nonce: [1; 16],
            },
        )
        .unwrap();
        let mut log = Group::default();
        log.append_local(create.id(), &create).unwrap();
        let dir = Dir::new();
        let path = dir.0.join("store.json");
        Self {
            me: identity(seed),
            log,
            group: id_of(create.id()),
            _dir: dir,
            path,
        }
    }

    fn gid(&self) -> [u8; 32] {
        *self.group.as_bytes()
    }

    fn root(&self) -> EventId {
        self.log
            .held
            .values()
            .find(|held| held.event.parents().is_empty())
            .unwrap()
            .event
            .id()
    }

    fn parents(&self) -> Vec<EventId> {
        self.log
            .resolution
            .next_parents(self.log.held.values().map(|held| &held.event))
    }

    fn event_at(&mut self, signer: u8, parents: &[EventId], body: EventBody) -> Event {
        let event = Event::sign(&identity(signer), self.gid(), parents, body).unwrap();
        self.log.append_local(self.gid(), &event).unwrap();
        event
    }

    fn event(&mut self, signer: u8, body: EventBody) -> Event {
        let parents = self.parents();
        self.event_at(signer, &parents, body)
    }

    fn add(&mut self, member: u8) -> Event {
        self.event(1, add_body(member))
    }

    fn tips(&self) -> Vec<LogTip> {
        Membership::new(self.group, &self.log).send_tips().unwrap()
    }

    fn message(
        &self,
        signer: u8,
        seq: u64,
        seen: &[MessageFingerprint],
        tips: &[LogTip],
        text: &str,
    ) -> GroupMessage {
        GroupMessage::sign(
            &identity(signer),
            self.gid(),
            seq,
            seen,
            tips,
            [seq as u8; 16],
            text,
        )
        .unwrap()
    }

    /// A message from `signer` citing the current tips.
    fn say(&self, signer: u8, seq: u64, text: &str) -> GroupMessage {
        self.message(signer, seq, &[], &self.tips(), text)
    }

    fn retract(&self, signer: u8, seq: u64, target: MessageId) -> Retract {
        Retract::sign(
            &identity(signer),
            self.gid(),
            seq,
            &[],
            &self.tips(),
            target,
        )
        .unwrap()
    }

    fn store(&self) -> MessageStore {
        self.store_with(Limits::default())
    }

    fn store_with(&self, limits: Limits) -> MessageStore {
        MessageStore::open(&self.path, self.me.id(), self.group, limits).unwrap()
    }

    fn run<R>(&self, clock: Clock, blocked: bool, work: impl FnOnce(&mut Env) -> R) -> R {
        let mut membership = Membership::new(self.group, &self.log);
        let blocked = move |_: &NodeId| blocked;
        let mut env = Env {
            identity: &self.me,
            membership: &mut membership,
            clock,
            blocked: &blocked,
            catchup: false,
            witness_members: None,
        };
        work(&mut env)
    }

    fn take(&self, store: &mut MessageStore, wire: &[u8]) -> Intake {
        self.take_with(store, wire, false, Clock::default())
    }

    fn take_with(
        &self,
        store: &mut MessageStore,
        wire: &[u8],
        blocked: bool,
        clock: Clock,
    ) -> Intake {
        self.run(clock, blocked, |env| {
            store.intake(&self.path, env, wire).unwrap()
        })
    }

    fn take_stub(&self, store: &mut MessageStore, stub: &[u8], retract: &[u8]) -> Intake {
        self.run(Clock::default(), false, |env| {
            store
                .intake_retracted_stub(&self.path, env, stub, retract)
                .unwrap()
        })
    }

    fn send(&self, store: &mut MessageStore, text: &str) -> Sent {
        self.run(Clock::default(), false, |env| {
            store.send_message(&self.path, env, [7; 16], text).unwrap()
        })
    }

    fn send_retract(&self, store: &mut MessageStore, target: MessageId) -> Sent {
        self.run(Clock::default(), false, |env| {
            store.send_retract(&self.path, env, target).unwrap()
        })
    }

    fn entries(&self, store: &MessageStore) -> Vec<Entry> {
        store.entries(&self.me).unwrap()
    }

    fn file_bytes(&self) -> Vec<u8> {
        std::fs::read(&self.path).unwrap()
    }

    fn file_json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.file_bytes()).unwrap()
    }
}

fn stored(intake: Intake) -> Stored {
    match intake {
        Intake::Stored(stored) => stored,
        other => panic!("expected a stored item, got {other:?}"),
    }
}

fn saved(sent: Sent) -> Saved {
    match sent {
        Sent::Saved(saved) => saved,
        other => panic!("expected a saved send, got {other:?}"),
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn decode(w: &World, wire: &[u8]) -> Header {
    GroupMessage::decode(wire, w.gid())
        .map(|message| message.signed().header().clone())
        .unwrap_or_else(|_| {
            Retract::decode(wire, w.gid())
                .unwrap()
                .signed()
                .header()
                .clone()
        })
}

// ---- intake: verification, sealing and storage ----

#[test]
fn a_member_message_is_verified_sealed_stored_and_read_back() {
    let mut w = World::new();
    w.add(2);
    let message = w.say(2, 1, "hello team");
    let mut store = w.store();
    let outcome = w.take(&mut store, message.wire());
    assert!(outcome.receipt_allowed());
    let stored = stored(outcome);
    assert_eq!(stored.id, message.id());
    assert_eq!(stored.kind, StoredKind::Message);
    assert_eq!(stored.conflict, None);
    let entries = w.entries(&store);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].kind, EntryKind::Message);
    assert_eq!(entries[0].author, node(2));
    assert_eq!(entries[0].seq, 1);
    assert_eq!(entries[0].text.as_deref(), Some("hello team"));
    // The text and salt are never written in the clear, and the file is private.
    let bytes = w.file_bytes();
    assert!(!contains(&bytes, b"hello team"));
    assert!(!contains(&bytes, &[1; 16]));
    assert_eq!(
        std::fs::metadata(&w.path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(w.path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    // A restart reads the same store.
    assert_eq!(w.entries(&w.store()), entries);
}

#[test]
fn a_duplicate_changes_nothing_and_still_allows_a_receipt() {
    let mut w = World::new();
    w.add(2);
    let message = w.say(2, 1, "once");
    let mut store = w.store();
    stored(w.take(&mut store, message.wire()));
    let before = w.file_bytes();
    let again = w.take(&mut store, message.wire());
    assert_eq!(again, Intake::Duplicate { id: message.id() });
    assert!(again.receipt_allowed());
    assert_eq!(w.file_bytes(), before);
    assert_eq!(store.len(), 1);
}

/// A valid third item for one (author, seq) is dropped but earns the receipt; an item nobody may
/// make never does, fork or not. The catch-up path follows the same rule.
#[test]
fn a_third_fork_earns_a_receipt_only_when_the_item_is_otherwise_valid() {
    let w = world_with_members();
    let mut store = w.store();
    // Member 2 has two items at seq 1; a third, a valid retract of their own message, is dropped.
    let one = w.say(2, 1, "one");
    let two = w.say(2, 1, "two");
    stored(w.take(&mut store, one.wire()));
    stored(w.take(&mut store, two.wire()));
    let third = w.retract(2, 1, one.id());
    let outcome = w.take(&mut store, third.wire());
    assert_eq!(
        outcome,
        Intake::ForkIgnored {
            author: node(2),
            seq: 1
        }
    );
    assert!(outcome.receipt_allowed());
    assert!(!store.contains(&third.id()));

    // Member 3 (not an admin) has two items at seq 1; a third that retracts member 2's message is
    // not allowed, so there is no receipt even though it would have been a further fork.
    let a = w.say(3, 1, "a");
    let b = w.say(3, 1, "b");
    stored(w.take(&mut store, a.wire()));
    stored(w.take(&mut store, b.wire()));
    let not_allowed = w.retract(3, 1, one.id());
    let outcome = w.take(&mut store, not_allowed.wire());
    assert_eq!(outcome, Intake::Refused(Refusal::NotAuthorised));
    assert!(!outcome.receipt_allowed());

    // Catch-up: member 2's third item at seq 1 is a retract of a message this node does not hold;
    // the dropped fork is reported as such, with a receipt, not as an unauthorised retract.
    let unheld = w.say(2, 9, "never delivered");
    let early = w.retract(2, 1, unheld.id());
    let outcome = w.take_stub(&mut store, unheld.stub().bytes(), early.wire());
    assert_eq!(
        outcome,
        Intake::ForkIgnored {
            author: node(2),
            seq: 1
        }
    );
    assert!(outcome.receipt_allowed());
    // A member's retract of someone else's stub is refused outright (not a member's to make).
    let other = w.retract(3, 2, unheld.id());
    assert_eq!(
        w.take_stub(&mut store, unheld.stub().bytes(), other.wire()),
        Intake::Refused(Refusal::NotAuthorised)
    );
    assert_eq!(store.len(), 4);
}

/// A copy of a held item with a damaged signature has the same ID, but it is not the item: it
/// must earn no receipt, and the held item stays as it was.
#[test]
fn a_duplicate_with_a_bad_signature_gets_no_receipt() {
    let w = world_with_members();
    let message = w.say(2, 1, "once");
    let retract = w.retract(2, 2, message.id());
    let mut store = w.store();
    stored(w.take(&mut store, message.wire()));
    stored(w.take(&mut store, retract.wire()));
    let before = w.file_bytes();
    // Flip the last bit of the signature (the stub is `M || signature`).
    let flip = |wire: &[u8], stub_len: usize| {
        let mut damaged = wire.to_vec();
        damaged[stub_len - 1] ^= 1;
        damaged
    };
    let damaged_message = flip(message.wire(), message.stub().bytes().len());
    let damaged_retract = flip(retract.wire(), retract.signed().bytes().len());
    for damaged in [&damaged_message, &damaged_retract] {
        let outcome = w.take(&mut store, damaged);
        assert_eq!(outcome, Intake::Refused(Refusal::BadSignature));
        assert!(!outcome.receipt_allowed());
    }
    // The genuine copies are still duplicates with a receipt, and nothing was rewritten.
    for genuine in [message.wire(), retract.wire()] {
        assert!(w.take(&mut store, genuine).receipt_allowed());
    }
    assert_eq!(w.file_bytes(), before);
    assert_eq!(store.len(), 2);

    // The catch-up form: the stub of a held message with a damaged signature is refused too,
    // even though the message is held and the retract alone would be a duplicate.
    let damaged_stub = flip(message.stub().bytes(), message.stub().bytes().len());
    let outcome = w.take_stub(&mut store, &damaged_stub, retract.wire());
    assert_eq!(outcome, Intake::Refused(Refusal::BadSignature));
    assert!(!outcome.receipt_allowed());
    let outcome = w.take_stub(&mut store, message.stub().bytes(), &damaged_retract);
    assert_eq!(outcome, Intake::Refused(Refusal::BadSignature));
    assert_eq!(w.file_bytes(), before);
}

#[test]
fn malformed_forged_and_unknown_evidence_is_refused_without_a_receipt() {
    let mut w = World::new();
    w.add(2);
    let tips = w.tips();
    let mut store = w.store();
    let refused = |intake: Intake| match intake {
        Intake::Refused(refusal) => {
            assert!(!Intake::Refused(refusal.clone()).receipt_allowed());
            refusal
        }
        other => panic!("expected a refusal, got {other:?}"),
    };
    // Not an item at all, and an item of another group.
    assert!(matches!(
        refused(w.take(&mut store, &[1, 2, 3])),
        Refusal::Malformed(_)
    ));
    let other_group = GroupMessage::sign(
        &identity(2),
        [0x77; 32],
        1,
        &[],
        &tips,
        [1; 16],
        "elsewhere",
    )
    .unwrap();
    assert_eq!(
        refused(w.take(&mut store, other_group.wire())),
        Refusal::Malformed(MessageError::WrongGroup)
    );
    // A signature that does not verify against the author's key.
    let message = w.message(2, 1, &[], &tips, "forged");
    let mut wire = message.wire().to_vec();
    wire[message.signed().header_bytes().len()] ^= 1;
    assert_eq!(refused(w.take(&mut store, &wire)), Refusal::BadSignature);
    // Signed correctly by someone who is not in the group.
    let stranger = w.message(9, 1, &[], &tips, "stranger");
    assert_eq!(
        refused(w.take(&mut store, stranger.wire())),
        Refusal::NotMember
    );
    // A cited membership event the node does not hold.
    let unknown = w.message(2, 1, &[], &[[9; 8]], "unknown");
    assert_eq!(
        refused(w.take(&mut store, unknown.wire())),
        Refusal::NoView(ViewError::UnknownTip([9; 8]))
    );
    assert_eq!(store.len(), 0);
    assert!(!w.path.exists(), "a refusal writes nothing");
}

#[test]
fn authority_is_the_member_list_at_the_cited_view() {
    let mut w = World::new();
    let added = w.add(2);
    let before = vec![prefix(&added)];
    let removed = w.event(1, EventBody::Remove(node(2)));
    let after = vec![prefix(&removed)];
    let mut store = w.store();
    // Written while a member: still good after the author was removed.
    let old = w.message(2, 1, &[], &before, "written while a member");
    assert_eq!(
        stored(w.take(&mut store, old.wire())).kind,
        StoredKind::Message
    );
    // Written at a view that excludes them: refused.
    let late = w.message(2, 2, &[], &after, "after removal");
    assert_eq!(
        w.take(&mut store, late.wire()),
        Intake::Refused(Refusal::NotMember)
    );
    // Added again: members once more at the newest view, and the old period grants nothing
    // to a view that excluded them.
    let rejoined = w.add(2);
    let back = w.message(2, 3, &[], &[prefix(&rejoined)], "back again");
    assert_eq!(
        stored(w.take(&mut store, back.wire())).kind,
        StoredKind::Message
    );
    let still_late = w.message(2, 4, &[], &after, "still outside");
    assert_eq!(
        w.take(&mut store, still_late.wire()),
        Intake::Refused(Refusal::NotMember)
    );
    assert_eq!(store.len(), 2);
}

#[test]
fn the_exact_key_of_the_adding_event_is_the_one_that_verifies() {
    // A node ID is the hash-bearing identity; an author whose signature is made by another
    // key than the one the add event carried never verifies, even if the ID is a member's.
    let mut w = World::new();
    w.add(2);
    let tips = w.tips();
    let genuine = w.message(2, 1, &[], &tips, "genuine");
    let impostor = GroupMessage::sign(&identity(3), w.gid(), 1, &[], &tips, [1; 16], "x").unwrap();
    // Rebuild the impostor's bytes with member 2's ID in the author field: the signature,
    // made by key 3 over key 3's header, cannot verify for key 2.
    let mut wire = impostor.wire().to_vec();
    wire[34..66].copy_from_slice(&node(2).as_bytes()[..]);
    let mut store = w.store();
    assert_eq!(
        w.take(&mut store, &wire),
        Intake::Refused(Refusal::BadSignature)
    );
    assert!(matches!(
        w.take(&mut store, genuine.wire()),
        Intake::Stored(_)
    ));
}

#[test]
fn an_ambiguous_prefix_gives_no_view_and_defers_a_send() {
    let mut w = World::new();
    let add_b = w.add(2);
    // A chain of events by a non-admin: held, not locally valid (so never cited), and each the
    // only child of the last, until the newest shares its first byte with the accepted open
    // branch `add_b`, the one tip a send cites.
    let mut last = add_b.id();
    let mut newest = None;
    for index in 0..4000_u32 {
        let event = Event::sign(
            &identity(2),
            w.gid(),
            &[last],
            EventBody::Add {
                identity: identity(100).public_key(),
                replaces: None,
                label: format!("x{index}"),
            },
        )
        .unwrap();
        let arrival = w.log.next_arrival().unwrap();
        w.log.hold(w.gid(), &event, arrival);
        last = event.id();
        if event.id()[0] == add_b.id()[0] {
            newest = Some(event);
            break;
        }
    }
    newest.expect("a collision with one byte within 4000 events");
    let tips = vec![prefix(&add_b)];
    let message = w.message(2, 1, &[], &tips, "cites an ambiguous prefix");
    let mut store = w.store();
    // Receive: no view is claimed.
    let mut membership = Membership::new(w.group, &w.log).with_prefix_len(1);
    let blocked = |_: &NodeId| false;
    let mut env = Env {
        identity: &w.me,
        membership: &mut membership,
        clock: Clock::default(),
        blocked: &blocked,
        catchup: false,
        witness_members: None,
    };
    assert_eq!(
        store.intake(&w.path, &mut env, message.wire()).unwrap(),
        Intake::Refused(Refusal::NoView(ViewError::AmbiguousTip(tips[0])))
    );
    // Send: deferred, with nothing written and no sequence number used.
    let sent = store
        .send_message(&w.path, &mut env, [7; 16], "hi")
        .unwrap();
    assert_eq!(sent, Sent::Deferred(Deferral::AmbiguousPrefix(tips[0])));
    assert_eq!(store.next_seq(), 1);
    assert!(!w.path.exists());
    // With the real 8-byte prefixes the same history is unambiguous and the send goes through.
    saved(w.send(&mut store, "hi"));
}

#[test]
fn more_than_eight_open_branches_defer_a_send_and_a_retract_until_a_change_joins_them() {
    let mut w = World::new();
    let root = w.root();
    for member in 2..=9 {
        w.event_at(1, &[root], add_body(member));
    }
    // Exactly eight open branches are named in full.
    let mut store = w.store();
    let first = saved(w.send(&mut store, "eight branches"));
    assert_eq!(decode(&w, &first.wire).log_tips.len(), 8);
    // A ninth is deferred, never truncated to eight.
    w.event_at(1, &[root], add_body(10));
    let before = w.file_bytes();
    assert_eq!(
        w.send(&mut store, "nine branches"),
        Sent::Deferred(Deferral::TooManyBranches(9))
    );
    assert_eq!(
        w.send_retract(&mut store, first.id),
        Sent::Deferred(Deferral::TooManyBranches(9))
    );
    assert_eq!(w.file_bytes(), before, "a deferral writes nothing");
    assert_eq!(store.next_seq(), 2, "a deferral uses no sequence number");
    // One membership change joins eight branches: two remain open, and the send works.
    w.add(11);
    let second = saved(w.send(&mut store, "after the join"));
    assert_eq!(second.seq, 2);
    assert_eq!(decode(&w, &second.wire).log_tips.len(), 2);
}

#[test]
fn missing_ancestry_gives_no_view_for_a_receive_and_defers_a_send() {
    let mut w = World::new();
    let first = w.add(2);
    let second = w.add(3);
    let message = w.message(3, 1, &[], &[prefix(&second)], "hello");
    // A hole below a held event (an evicted rejected event leaves one).
    w.log.held.remove(&first.id());
    w.log.recompute(w.gid());
    let mut store = w.store();
    assert_eq!(
        w.take(&mut store, message.wire()),
        Intake::Refused(Refusal::NoView(ViewError::MissingAncestry(vec![
            first.id()
        ])))
    );
    // The event with the hole is not locally valid, so a send leaves it out and cites the
    // accepted history it can fully show.
    let sent = saved(w.send(&mut store, "hi"));
    assert_eq!(decode(&w, &sent.wire).log_tips, vec![prefix_of(w.root())]);
}

#[test]
fn a_send_with_no_history_or_after_removal_is_deferred() {
    let mut none = World::new();
    none.log = Group::default();
    let mut store = none.store();
    assert_eq!(
        none.send(&mut store, "x"),
        Sent::Deferred(Deferral::NoHistory)
    );

    let mut w = World::as_member(2);
    w.add(2);
    let mut store = w.store();
    saved(w.send(&mut store, "while a member"));
    w.event(1, EventBody::Remove(node(2)));
    assert_eq!(
        w.send(&mut store, "after removal"),
        Sent::Deferred(Deferral::NotMember)
    );
    assert_eq!(store.next_seq(), 2);
}

// ---- retract ----

fn world_with_members() -> World {
    let mut w = World::new();
    w.add(2);
    w.add(3);
    w
}

fn sync(w: &World, store: &mut MessageStore, inputs: &[SyncInput]) -> Vec<Intake> {
    let eligible = w.log.resolution.members.keys().copied().collect();
    let mut membership = Membership::new(w.group, &w.log);
    let mut env = Env {
        identity: &w.me,
        membership: &mut membership,
        clock: Clock::default(),
        blocked: &|_| false,
        catchup: true,
        witness_members: Some(&eligible),
    };
    store.intake_sync_batch(&w.path, &mut env, inputs).unwrap()
}

#[test]
fn sync_witness_must_be_committed_direct_and_current_even_after_reopening() {
    for hidden in [true, false] {
        let mut w = world_with_members();
        let original = w.say(2, 1, "missed");
        let target = SyncInput::Message(original.wire().to_vec());
        let fp = original.signed().fingerprint();
        let witness = w.message(3, 1, &[fp], &w.tips(), "saw it");
        w.event(1, EventBody::Remove(node(2)));
        let mut store = w.store();
        let wait = Intake::Refused(Refusal::MissingWitness {
            component: fp,
            author: node(2),
        });
        assert_eq!(
            sync(&w, &mut store, std::slice::from_ref(&target)),
            std::slice::from_ref(&wait)
        );
        assert!(!w.path.exists(), "the refusal created a message store");
        let transitive = w.message(
            3,
            2,
            &[witness.signed().fingerprint()],
            &w.tips(),
            "indirect",
        );
        stored(w.take(&mut store, transitive.wire()));
        let before = w.file_bytes();
        assert_eq!(
            sync(&w, &mut store, std::slice::from_ref(&target)),
            std::slice::from_ref(&wait)
        );
        assert_eq!(w.file_bytes(), before);
        if hidden {
            stored(w.take_with(&mut store, witness.wire(), true, Clock::default()));
        } else {
            // A citation arriving earlier in the same batch is still uncommitted.
            let outcomes = sync(
                &w,
                &mut store,
                &[SyncInput::Message(witness.wire().to_vec()), target.clone()],
            );
            assert!(matches!(outcomes[0], Intake::Stored(_)));
            assert_eq!(outcomes[1], wait);
            // Model local forget: retain only the already verified signed header.
            let record = store.records.get_mut(&witness.id()).unwrap();
            record.kind = Kind::Stub;
            record.sealed = None;
            storage::write_private_state(
                &w.path,
                w.me.id(),
                &serde_json::to_vec(&store.file()).unwrap(),
                store.limits.bytes,
            )
            .unwrap();
        }
        let mut reopened = w.store();
        assert_eq!(
            reopened
                .catchup_serve(&w.me, &witness.signed().fingerprint())
                .unwrap(),
            ServedCatchup::Unavailable
        );
        assert!(!reopened.catchup_held().contains(&fp));
        let mut old = reopened.clone();
        assert!(matches!(
            sync(&w, &mut reopened, std::slice::from_ref(&target))[0],
            Intake::Stored(_)
        ));
        w.event(1, EventBody::Remove(node(3)));
        assert_eq!(sync(&w, &mut old, &[target]), [wait]);
    }
}

#[test]
fn sync_witness_for_a_retracted_pair_is_independent_for_each_signed_component() {
    let mut w = world_with_members();
    let original = w.say(2, 1, "suppressed");
    let proof = w.retract(2, 2, original.id());
    let pair = SyncInput::RetractedStub {
        stub: original.stub().bytes().to_vec(),
        retract: proof.wire().to_vec(),
    };
    let target_fp = original.signed().fingerprint();
    let proof_fp = proof.signed().fingerprint();
    let witness = w.message(3, 1, &[target_fp], &w.tips(), "saw original");
    let second = w.message(3, 2, &[proof_fp], &w.tips(), "saw retract");
    w.event(1, EventBody::Remove(node(2)));
    let mut store = w.store();
    stored(w.take(&mut store, witness.wire()));
    let before = w.file_bytes();
    assert_eq!(
        sync(&w, &mut store, std::slice::from_ref(&pair)),
        [Intake::Refused(Refusal::MissingWitness {
            component: proof_fp,
            author: node(2)
        })]
    );
    assert_eq!(w.file_bytes(), before);
    stored(w.take(&mut store, second.wire()));
    assert!(matches!(
        sync(&w, &mut store, &[pair])[0],
        Intake::Stored(_)
    ));
    assert!(matches!(
        store.catchup_serve(&w.me, &target_fp).unwrap(),
        ServedCatchup::RetractedStub { .. }
    ));
    assert!(
        w.entries(&w.store())
            .iter()
            .all(|entry| entry.text.as_deref() != Some("suppressed"))
    );
}

#[test]
fn sync_witness_cannot_supply_missing_history_or_come_from_a_pending_retract() {
    let mut w = world_with_members();
    let mut store = w.store();
    let unknown = w.message(2, 1, &[], &[[0x44; 8]], "no ancestry");
    let missing = w.say(2, 2, "unwitnessed");
    let mut seen = [
        unknown.signed().fingerprint(),
        missing.signed().fingerprint(),
    ];
    seen.sort_unstable();
    let pending = Retract::sign(&identity(3), w.gid(), 1, &seen, &w.tips(), [0x11; 32]).unwrap();
    stored(w.take(&mut store, pending.wire()));
    w.event(1, EventBody::Remove(node(2)));
    let before = w.file_bytes();
    let batch = [
        SyncInput::Message(unknown.wire().to_vec()),
        SyncInput::Message(missing.wire().to_vec()),
    ];
    let results = sync(&w, &mut store, &batch);
    assert!(matches!(results[0], Intake::Refused(Refusal::NoView(_))));
    assert!(matches!(
        results[1],
        Intake::Refused(Refusal::MissingWitness { .. })
    ));
    assert_eq!(w.file_bytes(), before);
    // An authorized admin retract is a witness even before its target arrives.
    let active = Retract::sign(&identity(1), w.gid(), 1, &seen, &w.tips(), [0x22; 32]).unwrap();
    stored(w.take(&mut store, active.wire()));
    let results = sync(&w, &mut store, &batch);
    assert!(matches!(results[0], Intake::Refused(Refusal::NoView(_))));
    assert!(matches!(results[1], Intake::Stored(_)));
}

#[test]
fn an_author_retracts_their_own_message_and_catch_up_serves_no_text() {
    let w = world_with_members();
    let message = w.say(2, 1, "oops");
    let retract = w.retract(2, 2, message.id());
    let mut store = w.store();
    stored(w.take(&mut store, message.wire()));
    assert_eq!(
        stored(w.take(&mut store, retract.wire())).kind,
        StoredKind::Retract {
            marked: true,
            visible: true
        }
    );
    let entries = w.entries(&store);
    let target = entries
        .iter()
        .find(|entry| entry.id == message.id())
        .unwrap();
    let mark = target.retracted.unwrap();
    assert_eq!(
        (mark.id, mark.by, mark.by_admin),
        (retract.id(), node(2), false)
    );
    // The phone keeps its delivered copy until it is forgotten, but never hands the text on.
    assert_eq!(target.text.as_deref(), Some("oops"));
    assert_eq!(
        store.served(&w.me, &message.id()).unwrap(),
        Some(Served::RetractedStub {
            stub: message.stub().bytes().to_vec(),
            retract: retract.wire().to_vec(),
        })
    );
    assert_eq!(store.served(&w.me, &retract.id()).unwrap(), None);
    // A message that is not retracted is served as a whole.
    let other = w.say(3, 1, "stays");
    stored(w.take(&mut store, other.wire()));
    assert_eq!(
        store.served(&w.me, &other.id()).unwrap(),
        Some(Served::Message {
            wire: other.wire().to_vec()
        })
    );
}

#[test]
fn an_admin_retracts_another_members_message_and_a_plain_member_cannot() {
    let w = world_with_members();
    let message = w.say(2, 1, "disputed");
    let mut store = w.store();
    stored(w.take(&mut store, message.wire()));
    // C is a member but not an admin and did not write it.
    let by_c = w.retract(3, 1, message.id());
    assert_eq!(
        w.take(&mut store, by_c.wire()),
        Intake::Refused(Refusal::NotAuthorised)
    );
    assert!(!store.contains(&by_c.id()));
    let by_admin = w.retract(1, 1, message.id());
    let stored = stored(w.take(&mut store, by_admin.wire()));
    assert_eq!(
        stored.kind,
        StoredKind::Retract {
            marked: true,
            visible: true
        }
    );
    let mark = w.entries(&store)[0].retracted.unwrap();
    assert!(mark.by_admin);
    assert_eq!(mark.by, node(1));
}

#[test]
fn an_admin_retract_that_arrives_first_keeps_the_text_from_ever_being_stored() {
    let w = world_with_members();
    let message = w.say(2, 1, "too late to hide");
    let retract = w.retract(1, 1, message.id());
    let mut store = w.store();
    assert_eq!(
        stored(w.take(&mut store, retract.wire())).kind,
        StoredKind::Retract {
            marked: false,
            visible: false
        }
    );
    let arrival = w.take(&mut store, message.wire());
    assert!(arrival.receipt_allowed(), "the sender's outbox is cleared");
    assert_eq!(stored(arrival).kind, StoredKind::RetractedOnArrival);
    let entries = w.entries(&store);
    let target = entries
        .iter()
        .find(|entry| entry.id == message.id())
        .unwrap();
    assert_eq!(target.kind, EntryKind::RetractedStub);
    assert_eq!(target.text, None);
    assert!(target.retracted.unwrap().by_admin);
    assert!(!contains(&w.file_bytes(), b"too late to hide"));
    assert!(matches!(
        store.served(&w.me, &message.id()).unwrap(),
        Some(Served::RetractedStub { .. })
    ));
}

#[test]
fn a_members_retract_waits_for_its_target_and_applies_only_for_the_author() {
    let w = world_with_members();
    // B retracts their own message before it arrives: held as pending, then applied.
    let mine = w.say(2, 1, "hide me");
    let by_author = w.retract(2, 2, mine.id());
    let mut store = w.store();
    assert_eq!(
        stored(w.take(&mut store, by_author.wire())).kind,
        StoredKind::PendingRetract
    );
    assert_eq!(w.entries(&store)[0].kind, EntryKind::PendingRetract);
    assert_eq!(
        stored(w.take(&mut store, mine.wire())).kind,
        StoredKind::RetractedOnArrival
    );
    let entries = w.entries(&store);
    assert!(entries.iter().any(|entry| entry.kind == EntryKind::Retract));
    assert!(
        !entries
            .iter()
            .any(|entry| entry.kind == EntryKind::PendingRetract)
    );
    assert!(!contains(&w.file_bytes(), b"hide me"));

    // C retracts B's message before it arrives: B's message is delivered normally and the
    // forged retract is discarded, then refused if it comes again.
    let w = world_with_members();
    let victim = w.say(2, 1, "not yours to remove");
    let forged = w.retract(3, 1, victim.id());
    let mut store = w.store();
    assert_eq!(
        stored(w.take(&mut store, forged.wire())).kind,
        StoredKind::PendingRetract
    );
    assert_eq!(
        stored(w.take(&mut store, victim.wire())).kind,
        StoredKind::Message
    );
    assert!(!store.contains(&forged.id()));
    assert_eq!(store.len(), 1);
    assert_eq!(
        w.take(&mut store, forged.wire()),
        Intake::Refused(Refusal::NotAuthorised)
    );
    assert_eq!(w.entries(&store)[0].retracted, None);
}

#[test]
fn the_pending_retract_cap_refuses_the_next_one_and_evicts_nobody() {
    let w = world_with_members();
    let mut store = w.store_with(Limits {
        pending: 2,
        ..Limits::default()
    });
    let retracts: Vec<Retract> = (1..=3)
        .map(|seq| w.retract(3, seq, [seq as u8; 32]))
        .collect();
    for retract in &retracts[..2] {
        assert_eq!(
            stored(w.take(&mut store, retract.wire())).kind,
            StoredKind::PendingRetract
        );
    }
    // The third is refused: no receipt, not held, nobody's retract leaves and no watermark rises.
    let refused = w.take(&mut store, retracts[2].wire());
    assert_eq!(refused, Intake::Refused(Refusal::PendingRetractsFull));
    assert!(!refused.receipt_allowed());
    assert_eq!(store.counts(), (0, 2));
    assert!(store.contains(&retracts[0].id()) && store.contains(&retracts[1].id()));
    assert!(!store.contains(&retracts[2].id()));
    assert_eq!(store.watermark(node(3)), None);
    // Another author's pending retract is refused too, and the first author's floor stays put.
    let other = w.retract(2, 1, [9; 32]);
    assert_eq!(
        w.take(&mut store, other.wire()),
        Intake::Refused(Refusal::PendingRetractsFull)
    );
    assert_eq!(store.watermark(node(2)), None);
    // A retract that needs no waiting (its target is held) is not limited by the cap.
    let message = w.say(2, 2, "target");
    stored(w.take(&mut store, message.wire()));
    let own = w.retract(2, 3, message.id());
    assert!(matches!(
        stored(w.take(&mut store, own.wire())).kind,
        StoredKind::Retract { .. }
    ));
    // A waiting retract that has just been settled frees its place.
    let w = world_with_members();
    let target = w.say(3, 4, "late target");
    let waiting = w.retract(3, 5, target.id());
    let mut store = w.store_with(Limits {
        pending: 1,
        ..Limits::default()
    });
    assert_eq!(
        stored(w.take(&mut store, waiting.wire())).kind,
        StoredKind::PendingRetract
    );
    assert_eq!(
        w.take(&mut store, retracts[0].wire()),
        Intake::Refused(Refusal::PendingRetractsFull)
    );
    stored(w.take(&mut store, target.wire()));
    assert_eq!(
        stored(w.take(&mut store, retracts[0].wire())).kind,
        StoredKind::PendingRetract
    );
}

#[test]
fn a_retract_cannot_name_another_retract() {
    let w = world_with_members();
    let message = w.say(2, 1, "x");
    let first = w.retract(2, 2, message.id());
    let mut store = w.store();
    stored(w.take(&mut store, message.wire()));
    stored(w.take(&mut store, first.wire()));
    let second = w.retract(1, 1, first.id());
    assert_eq!(
        w.take(&mut store, second.wire()),
        Intake::Refused(Refusal::TargetNotMessage)
    );
}

#[test]
fn a_retracted_stub_and_its_retract_are_taken_in_together_or_not_at_all() {
    let w = world_with_members();
    let message = w.say(2, 1, "gone before it came");
    let stub = message.stub();
    let admin = w.retract(1, 1, message.id());
    let mut store = w.store();
    assert_eq!(
        stored(w.take_stub(&mut store, stub.bytes(), admin.wire())).kind,
        StoredKind::RetractedOnArrival
    );
    assert_eq!(store.len(), 2);
    assert_eq!(
        store.served(&w.me, &message.id()).unwrap(),
        Some(Served::RetractedStub {
            stub: stub.bytes().to_vec(),
            retract: admin.wire().to_vec()
        })
    );
    assert!(!contains(&w.file_bytes(), b"gone before it came"));

    // The author's own retract is enough.
    let w = world_with_members();
    let message = w.say(2, 1, "mine");
    let own = w.retract(2, 2, message.id());
    let mut store = w.store();
    assert!(matches!(
        w.take_stub(&mut store, message.stub().bytes(), own.wire()),
        Intake::Stored(_)
    ));

    // Another member's retract is not, and nothing is kept.
    let w = world_with_members();
    let message = w.say(2, 1, "not retractable by C");
    let by_c = w.retract(3, 1, message.id());
    let mut store = w.store();
    assert_eq!(
        w.take_stub(&mut store, message.stub().bytes(), by_c.wire()),
        Intake::Refused(Refusal::NotAuthorised)
    );
    assert_eq!(store.len(), 0);
    assert!(!w.path.exists());

    // The retract must name this stub; garbage and non-members are refused.
    let other = w.say(2, 2, "another");
    let admin = w.retract(1, 1, other.id());
    assert_eq!(
        w.take_stub(&mut store, message.stub().bytes(), admin.wire()),
        Intake::Refused(Refusal::TargetMismatch)
    );
    // The mismatch is judged only after both signatures check out: a stub whose signature is
    // damaged is a bad signature (invalid), not a mismatch, and neither is "malformed".
    let mut damaged = message.stub().bytes().to_vec();
    *damaged.last_mut().unwrap() ^= 1;
    assert_eq!(
        w.take_stub(&mut store, &damaged, admin.wire()),
        Intake::Refused(Refusal::BadSignature)
    );
    assert!(matches!(
        w.take_stub(&mut store, &[1, 2, 3], admin.wire()),
        Intake::Refused(Refusal::Malformed(_))
    ));
    let stranger = w.message(9, 1, &[], &w.tips(), "stranger");
    let for_stranger = w.retract(1, 1, stranger.id());
    assert_eq!(
        w.take_stub(&mut store, stranger.stub().bytes(), for_stranger.wire()),
        Intake::Refused(Refusal::NotMember)
    );
    assert_eq!(store.len(), 0);

    // A message already held is retracted by the same call.
    let held = w.say(2, 3, "held first");
    stored(w.take(&mut store, held.wire()));
    let admin = w.retract(1, 2, held.id());
    assert_eq!(
        stored(w.take_stub(&mut store, held.stub().bytes(), admin.wire())).kind,
        StoredKind::Retract {
            marked: true,
            visible: true
        }
    );
}

#[test]
fn pruning_a_retract_never_brings_the_message_back() {
    let w = world_with_members();
    let message = w.say(2, 1, "stay retracted");
    let retract = w.retract(2, 2, message.id());
    // No room for any stub or retract: each is evicted right after it is kept.
    let mut store = w.store_with(Limits {
        stubs: 0,
        ..Limits::default()
    });
    stored(w.take(&mut store, message.wire()));
    stored(w.take(&mut store, retract.wire()));
    assert!(!store.contains(&retract.id()));
    let entries = w.entries(&store);
    assert_eq!(entries.len(), 1);
    assert!(
        entries[0].retracted.is_some(),
        "the mark stays with the message"
    );
    assert_eq!(
        store.served(&w.me, &message.id()).unwrap(),
        None,
        "with its proof gone it is not served at all"
    );
    assert_eq!(store.watermark(node(2)), Some(2));
    assert_eq!(
        w.take(&mut store, retract.wire()),
        Intake::Refused(Refusal::Unavailable {
            author: node(2),
            seq: 2
        })
    );
}

// ---- blocked authors ----

#[test]
fn chat_pages_count_only_visible_rows_and_keep_retractions_in_place() {
    let w = world_with_members();
    let mut store = w.store();
    let first = saved(w.send(&mut store, "first"));
    let hidden = w.say(2, 1, "hidden at intake");
    stored(w.take_with(&mut store, hidden.wire(), true, Clock::default()));
    let blocked = w.say(3, 1, "blocked after intake");
    stored(w.take(&mut store, blocked.wire()));
    let middle = saved(w.send(&mut store, "later retracted"));
    let last = saved(w.send(&mut store, "last"));
    let retract = saved(w.send_retract(&mut store, middle.id));

    let blocks = [node(3)];
    let ChatPage {
        rows: page, next, ..
    } = store.chat_page(&w.me, &blocks, 0, 2, None, None).unwrap();
    assert_eq!(next, Some(2));
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].id, middle.id);
    assert_eq!(page[0].text, None);
    assert_eq!(page[1].text.as_deref(), Some("last"));
    let ChatPage {
        rows: page, next, ..
    } = store.chat_page(&w.me, &blocks, 2, 2, None, None).unwrap();
    assert_eq!(next, None);
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].id, first.id);
    assert!(store.visible_target(last.id, &blocks));
    for id in [hidden.id(), blocked.id(), middle.id, retract.id] {
        assert!(!store.visible_target(id, &blocks));
    }
    assert!(store.visible_target(blocked.id(), &[]));
    assert!(!store.visible_target(hidden.id(), &[]));
    let (preview, incoming, _) = store.chat_activity(&w.me, &blocks).unwrap();
    assert_eq!(preview.unwrap().id, last.id);
    assert!(incoming.is_empty());
    assert_eq!(
        store.chat_activity(&w.me, &[]).unwrap().1,
        vec![blocked.id()]
    );
}

// ---- chat order (E-72) ----

/// A message by `signer` that had seen `seen`.
fn reply(w: &World, signer: u8, seq: u64, seen: &[&GroupMessage], text: &str) -> GroupMessage {
    let mut cited: Vec<MessageFingerprint> = seen
        .iter()
        .map(|message| message.signed().fingerprint())
        .collect();
    cited.sort_unstable();
    w.message(signer, seq, &cited, &w.tips(), text)
}

fn chat(store: &MessageStore, w: &World, blocked: &[NodeId], since: Option<MessageId>) -> ChatPage {
    store
        .chat_page(&w.me, blocked, 0, 256, since, None)
        .unwrap()
}

#[test]
fn return_gaps_follow_cited_periods_across_page_edges() {
    let mut w = World::as_member(2);
    let added = w.add(2);
    let mut store = w.store();
    let old = w.message(1, 1, &[], &[prefix(&added)], "before");
    stored(w.take(&mut store, old.wire()));
    let gaps = |w: &World, store: &MessageStore, start| {
        let membership = Membership::new(w.group, &w.log);
        store
            .chat_page(&w.me, &[], start, 1, None, Some(&membership))
            .unwrap()
            .return_gaps
    };
    assert!(gaps(&w, &store, 0).is_empty());
    w.event(1, EventBody::Remove(node(2)));
    assert!(gaps(&w, &store, 0).is_empty());
    let back = w.add(2);
    assert_eq!(gaps(&w, &store, 0), [1]);
    let new = w.message(1, 2, &[], &[prefix(&back)], "after");
    stored(w.take(&mut store, new.wire()));
    assert_eq!(gaps(&w, &store, 0), [0]);
    assert!(gaps(&w, &store, 1).is_empty());
    w.event(1, EventBody::Remove(node(2)));
    w.add(2);
    assert_eq!(gaps(&w, &store, 0), [0, 1]);
    assert!(gaps(&w, &store, 1).is_empty());
}

fn gaps_at(w: &World, store: &MessageStore, start: usize, limit: usize) -> Vec<usize> {
    let membership = Membership::new(w.group, &w.log);
    store
        .chat_page(&w.me, &[], start, limit, None, Some(&membership))
        .unwrap()
        .return_gaps
}

/// Two absences, a post after each return, read one row at a time and all at once (E-83 L6).
/// The second absence arrives as a removal and a re-add together, as for a removal the person
/// never confirmed. Each divider sits on exactly one page, above the first post after it.
#[test]
fn return_gaps_place_each_absence_above_the_post_that_follows_it_on_every_page() {
    let mut w = World::as_member(2);
    let added = w.add(2);
    let mut store = w.store();
    let old = w.message(1, 1, &[], &[prefix(&added)], "before");
    stored(w.take(&mut store, old.wire()));
    w.event(1, EventBody::Remove(node(2)));
    let back = w.add(2);
    let first = w.message(1, 2, &[], &[prefix(&back)], "after the first return");
    stored(w.take(&mut store, first.wire()));
    w.event(1, EventBody::Remove(node(2)));
    let again = w.add(2);
    let second = w.message(1, 3, &[], &[prefix(&again)], "after the second return");
    stored(w.take(&mut store, second.wire()));
    // Rows oldest to newest: before, first, second.
    assert_eq!(gaps_at(&w, &store, 0, 3), [1, 2]);
    // Newest page alone: only the second divider; the first sits on an older page.
    assert_eq!(gaps_at(&w, &store, 0, 1), [0]);
    assert_eq!(gaps_at(&w, &store, 1, 1), [0]);
    assert!(gaps_at(&w, &store, 2, 1).is_empty());
    // Two rows a page: the first divider is between the two rows of the older page.
    assert_eq!(gaps_at(&w, &store, 0, 2), [0, 1]);
    assert!(gaps_at(&w, &store, 2, 2).is_empty());
}

/// Leaving by choice is an absence like a removal; a later post citing the old log is not
/// moved below the divider, and a post written before the leave never gets one.
#[test]
fn return_gaps_count_a_voluntary_leave() {
    let mut w = World::as_member(2);
    let added = w.add(2);
    let mut store = w.store();
    let old = w.message(1, 1, &[], &[prefix(&added)], "before");
    stored(w.take(&mut store, old.wire()));
    w.event(2, EventBody::Leave);
    assert!(
        gaps_at(&w, &store, 0, 10).is_empty(),
        "still out: no divider yet"
    );
    let back = w.add(2);
    assert_eq!(
        gaps_at(&w, &store, 0, 10),
        [1],
        "back, nothing new yet: divider at the end"
    );
    let new = w.message(1, 2, &[], &[prefix(&back)], "after");
    stored(w.take(&mut store, new.wire()));
    assert_eq!(gaps_at(&w, &store, 0, 10), [1]);
}

/// Two concurrent re-adds end one absence: one divider, not two.
#[test]
fn return_gaps_show_one_divider_for_concurrent_re_adds() {
    let mut w = World::as_member(2);
    let added = w.add(2);
    let mut store = w.store();
    let old = w.message(1, 1, &[], &[prefix(&added)], "before");
    stored(w.take(&mut store, old.wire()));
    w.event(1, EventBody::Remove(node(2)));
    let parents = w.parents();
    let body = |label: &str| EventBody::Add {
        identity: identity(2).public_key(),
        replaces: None,
        label: label.into(),
    };
    let one = w.event_at(1, &parents, body("m2a"));
    let two = w.event_at(1, &parents, body("m2b"));
    let mut tips = vec![prefix(&one), prefix(&two)];
    tips.sort_unstable();
    let new = w.message(1, 2, &[], &tips, "after");
    stored(w.take(&mut store, new.wire()));
    assert_eq!(gaps_at(&w, &store, 0, 10), [1]);
}

fn ids(page: &ChatPage) -> Vec<MessageId> {
    page.rows.iter().map(|row| row.id).collect()
}

#[test]
fn a_message_fetched_later_stands_above_the_reply_that_had_seen_it() {
    let w = world_with_members();
    let mut store = w.store();
    let first = w.say(2, 1, "where shall we meet?");
    let answer = reply(&w, 3, 1, &[&first], "at the station");
    stored(w.take(&mut store, answer.wire()));
    let before = chat(&store, &w, &[], None);
    assert_eq!(ids(&before), vec![answer.id()]);
    assert_eq!(before.last_arrived, Some(answer.id()));
    assert_eq!(before.earlier, None, "no since, no count");
    // Catch-up brings the message the answer had seen.
    let outcomes = sync(&w, &mut store, &[SyncInput::Message(first.wire().to_vec())]);
    assert!(matches!(outcomes[0], Intake::Stored(_)), "{outcomes:?}");
    let after = chat(&store, &w, &[], before.last_arrived);
    assert_eq!(ids(&after), vec![first.id(), answer.id()]);
    assert_eq!(after.earlier, Some(vec![first.id()]));
    assert_eq!(
        after.rows.iter().map(|row| row.earlier).collect::<Vec<_>>(),
        vec![true, false]
    );
    assert_eq!(after.last_arrived, Some(first.id()), "it arrived last");
    // From the new mark nothing is earlier; an unknown mark gives no count at all.
    assert_eq!(
        chat(&store, &w, &[], after.last_arrived).earlier,
        Some(vec![])
    );
    assert_eq!(chat(&store, &w, &[], Some([9; 32])).earlier, None);
    // The preview is the bottom row; the owner's own listing stays in arrival order.
    let (preview, incoming, _) = store.chat_activity(&w.me, &[]).unwrap();
    assert_eq!(preview.unwrap().id, answer.id());
    assert_eq!(incoming.len(), 2);
    let arrival: Vec<_> = w.entries(&store).iter().map(|entry| entry.id).collect();
    assert_eq!(arrival, vec![answer.id(), first.id()]);
}

#[test]
fn chats_sort_a_group_by_its_newest_arrival_also_above_the_bottom_row() {
    // E-77: the late message stands above the bottom row, but the group moved up in Chats.
    let w = world_with_members();
    let mut store = w.store();
    let at = |wall| Clock {
        wall: Some(wall),
        grace_over: false,
    };
    let first = w.say(2, 1, "where shall we meet?");
    let answer = reply(&w, 3, 1, &[&first], "at the station");
    stored(w.take_with(&mut store, answer.wire(), false, at(T0)));
    assert_eq!(store.chat_activity(&w.me, &[]).unwrap().2, Some(T0));
    stored(w.take_with(&mut store, first.wire(), false, at(T0 + 60_000)));
    let (preview, _, newest) = store.chat_activity(&w.me, &[]).unwrap();
    assert_eq!(preview.unwrap().id, answer.id(), "the bottom row stays");
    assert_eq!(
        newest,
        Some(T0 + 60_000),
        "but the group's time is the late arrival's"
    );
    // A message the person does not see does not move the group.
    assert_eq!(store.chat_activity(&w.me, &[node(2)]).unwrap().2, Some(T0));
    assert_eq!(
        w.store().chat_activity(&w.me, &[]).unwrap().2,
        Some(T0 + 60_000)
    );
}

#[test]
fn a_reply_goes_after_what_it_answers_and_one_authors_messages_by_number() {
    let w = world_with_members();
    let mut store = w.store();
    let question = w.say(2, 1, "question");
    let second = w.say(2, 2, "and a second thought");
    let answer = reply(&w, 3, 1, &[&question], "answer");
    // Arrival: the answer, then the author's second message, then the question.
    for message in [&answer, &second, &question] {
        stored(w.take(&mut store, message.wire()));
    }
    let page = chat(&store, &w, &[], None);
    assert_eq!(ids(&page), vec![question.id(), answer.id(), second.id()]);
    // A new message that nothing had seen goes to the bottom and nothing moves.
    let mine = saved(w.send(&mut store, "mine"));
    let page = chat(&store, &w, &[], None);
    assert_eq!(
        ids(&page),
        vec![question.id(), answer.id(), second.id(), mine.id]
    );
}

#[test]
fn hidden_retract_and_blocked_records_still_link_what_the_chat_shows() {
    let w = world_with_members();
    // A blocked author's stub (hidden at intake) links its own author's later message.
    let mut store = w.store();
    let root = w.say(2, 1, "root");
    let hidden = reply(&w, 3, 1, &[&root], "hidden at intake");
    let next = w.say(3, 2, "after the hidden one");
    stored(w.take(&mut store, next.wire()));
    assert_eq!(
        stored(w.take_with(&mut store, hidden.wire(), true, Clock::default())).kind,
        StoredKind::Hidden
    );
    stored(w.take(&mut store, root.wire()));
    assert_eq!(
        ids(&chat(&store, &w, &[], None)),
        vec![root.id(), next.id()]
    );

    // A retract the chat does not show links what it had seen to what had seen it.
    let w = world_with_members();
    let mut store = w.store();
    let target = w.say(2, 1, "taken back");
    let retract = Retract::sign(
        &identity(2),
        w.gid(),
        2,
        &[target.signed().fingerprint()],
        &w.tips(),
        target.id(),
    )
    .unwrap();
    let mut seen = vec![retract.signed().fingerprint()];
    seen.sort_unstable();
    let later = w.message(3, 1, &seen, &w.tips(), "written after the retract");
    stored(w.take(&mut store, later.wire()));
    stored(w.take(&mut store, retract.wire()));
    stored(w.take(&mut store, target.wire()));
    let page = chat(&store, &w, &[], None);
    assert_eq!(ids(&page), vec![target.id(), later.id()]);
    assert_eq!(page.rows[0].text, None, "a retracted placeholder");

    // A message by an author blocked after it arrived is not shown and still links.
    let mut w = world_with_members();
    w.add(4);
    let mut store = w.store();
    let base = w.say(2, 1, "base");
    let blocked = reply(&w, 3, 1, &[&base], "by an author blocked later");
    let after = reply(&w, 4, 1, &[&blocked], "after the blocked one");
    for message in [&after, &blocked, &base] {
        stored(w.take(&mut store, message.wire()));
    }
    let page = chat(&store, &w, &[node(3)], None);
    assert_eq!(
        ids(&page),
        vec![base.id(), after.id()],
        "base and after keep their link through the blocked message"
    );
}

#[test]
fn every_page_is_a_slice_of_one_order() {
    let w = world_with_members();
    let mut store = w.store();
    // Twelve messages of two authors, each answering the one before, taken in out of order.
    let mut written: Vec<GroupMessage> = Vec::new();
    for index in 0..12_u64 {
        let signer = 2 + (index % 2) as u8;
        let seq = index / 2 + 1;
        let seen: Vec<&GroupMessage> = written.last().into_iter().collect();
        written.push(reply(&w, signer, seq, &seen, &format!("text {index}")));
    }
    for index in [5, 0, 11, 2, 3, 9, 1, 4, 10, 6, 8, 7] {
        stored(w.take(&mut store, written[index].wire()));
    }
    let whole = ids(&chat(&store, &w, &[], None));
    let expected: Vec<_> = written.iter().map(GroupMessage::id).collect();
    assert_eq!(whole, expected, "the order of writing");
    for limit in 1..=5 {
        let mut pages = Vec::new();
        let mut start = Some(0);
        while let Some(at) = start {
            let page = store.chat_page(&w.me, &[], at, limit, None, None).unwrap();
            pages.push(ids(&page));
            start = page.next;
        }
        let joined: Vec<_> = pages.into_iter().rev().flatten().collect();
        assert_eq!(joined, whole, "pages of {limit}");
    }
}

#[test]
fn a_late_own_message_above_an_older_reply_never_counts_as_earlier() {
    let w = world_with_members();
    let mut store = w.store();
    let own = w.say(1, 1, "question");
    let answer = reply(&w, 2, 1, &[&own], "answer");
    stored(w.take(&mut store, answer.wire()));
    let mark = chat(&store, &w, &[], None).last_arrived;
    stored(w.take(&mut store, own.wire()));
    let page = chat(&store, &w, &[], mark);
    assert_eq!(ids(&page), vec![own.id(), answer.id()]);
    assert_eq!(page.earlier, Some(vec![]));
    assert!(!page.rows[0].earlier);
}

#[test]
fn only_incoming_texts_above_older_rows_count_as_earlier() {
    let w = world_with_members();
    let mut store = w.store();
    let base = w.say(2, 1, "base");
    let missed = reply(&w, 3, 1, &[&base], "missed");
    let answer = reply(&w, 2, 2, &[&missed], "answer");
    stored(w.take(&mut store, base.wire()));
    stored(w.take(&mut store, answer.wire()));
    let mark = chat(&store, &w, &[], None).last_arrived;
    assert_eq!(mark, Some(answer.id()));
    // A new message at the bottom is not earlier, the missed one above the answer is.
    let bottom = reply(&w, 3, 2, &[&answer], "at the bottom");
    stored(w.take(&mut store, bottom.wire()));
    stored(w.take(&mut store, missed.wire()));
    let page = chat(&store, &w, &[], mark);
    assert_eq!(
        ids(&page),
        vec![base.id(), missed.id(), answer.id(), bottom.id()]
    );
    assert_eq!(page.earlier, Some(vec![missed.id()]));
    assert!(page.rows[1].earlier && !page.rows[3].earlier);
    // Once it is retracted it has nothing to read and is not counted.
    let retract = Retract::sign(&identity(3), w.gid(), 3, &[], &w.tips(), missed.id()).unwrap();
    stored(w.take(&mut store, retract.wire()));
    assert_eq!(chat(&store, &w, &[], mark).earlier, Some(vec![]));
    // A mark whose author is now blocked is not a row any more: no count.
    assert_eq!(chat(&store, &w, &[node(2)], mark).earlier, None);
    // Own messages never count: they are written here and go to the bottom.
    let mark = chat(&store, &w, &[], None).last_arrived;
    saved(w.send(&mut store, "mine"));
    assert_eq!(chat(&store, &w, &[], mark).earlier, Some(vec![]));
}

#[test]
fn a_blocked_authors_message_is_kept_as_a_text_free_stub() {
    let w = world_with_members();
    let message = w.say(2, 1, "secret words");
    let mut store = w.store();
    let outcome = w.take_with(&mut store, message.wire(), true, Clock::default());
    assert!(outcome.receipt_allowed());
    assert_eq!(stored(outcome).kind, StoredKind::Hidden);
    let entries = w.entries(&store);
    assert_eq!(entries[0].kind, EntryKind::Hidden);
    assert_eq!(entries[0].text, None);
    assert!(!contains(&w.file_bytes(), b"secret words"));
    let file = w.file_json();
    assert_eq!(file["records"][0]["kind"], "stub");
    assert_eq!(file["records"][0]["hidden"], true);
    assert!(file["records"][0].get("sealed").is_none());
    assert_eq!(store.served(&w.me, &message.id()).unwrap(), None);
    // Unblocking lets future messages through; the stub stays hidden.
    assert_eq!(
        w.take(&mut store, message.wire()),
        Intake::Duplicate { id: message.id() }
    );
    let later = w.say(2, 2, "visible now");
    assert_eq!(
        stored(w.take(&mut store, later.wire())).kind,
        StoredKind::Message
    );
    assert_eq!(
        w.entries(&store)
            .iter()
            .filter(|entry| entry.kind == EntryKind::Hidden)
            .count(),
        1
    );
}

#[test]
fn a_blocked_authors_retract_still_applies_and_a_hidden_stub_can_become_proof() {
    let w = world_with_members();
    let message = w.say(3, 1, "from C");
    let mut store = w.store();
    w.take_with(&mut store, message.wire(), true, Clock::default());
    // The admin is blocked here too, and the retract still resolves.
    let retract = w.retract(1, 1, message.id());
    let outcome = w.take_with(&mut store, retract.wire(), true, Clock::default());
    assert_eq!(
        stored(outcome).kind,
        StoredKind::Retract {
            marked: true,
            visible: false
        }
    );
    // The hidden stub is never shown, and with a valid retract it is now proof for catch-up.
    assert_eq!(w.entries(&store)[0].kind, EntryKind::Hidden);
    assert!(matches!(
        store.served(&w.me, &message.id()).unwrap(),
        Some(Served::RetractedStub { .. })
    ));
}

/// A personal block wins over a retract that covered the message, on both ways in: the stub is
/// hidden (never shown, never an app wake-up) and still carries the retract's mark.
#[test]
fn a_blocked_authors_retracted_message_is_hidden_on_either_path() {
    for catch_up in [false, true] {
        let w = world_with_members();
        let message = w.say(3, 1, "from C");
        let retract = w.retract(1, 1, message.id());
        let mut store = w.store();
        stored(w.take_with(&mut store, retract.wire(), true, Clock::default()));
        let outcome = if catch_up {
            // The retract is held already; the stub arrives with a copy of it.
            w.run(Clock::default(), true, |env| {
                store
                    .intake_retracted_stub(&w.path, env, message.stub().bytes(), retract.wire())
                    .unwrap()
            })
        } else {
            w.take_with(&mut store, message.wire(), true, Clock::default())
        };
        assert_eq!(
            stored(outcome).kind,
            StoredKind::Hidden,
            "catch_up {catch_up}"
        );
        let entry = w
            .entries(&store)
            .into_iter()
            .find(|entry| entry.id == message.id())
            .unwrap();
        assert_eq!(entry.kind, EntryKind::Hidden);
        assert_eq!(entry.retracted.map(|mark| mark.id), Some(retract.id()));
        assert!(matches!(
            store.served(&w.me, &message.id()).unwrap(),
            Some(Served::RetractedStub { .. })
        ));
    }
}

#[test]
fn a_pruned_hidden_stub_cannot_let_a_late_copy_show_its_text() {
    let w = world_with_members();
    let first = w.say(2, 1, "hidden first");
    let second = w.say(2, 2, "hidden second");
    let mut store = w.store_with(Limits {
        stubs: 1,
        ..Limits::default()
    });
    w.take_with(&mut store, first.wire(), true, Clock::default());
    w.take_with(&mut store, second.wire(), true, Clock::default());
    assert!(!store.contains(&first.id()));
    // The author is unblocked now; the late copy is still not shown.
    assert_eq!(
        w.take(&mut store, first.wire()),
        Intake::Refused(Refusal::Unavailable {
            author: node(2),
            seq: 1
        })
    );
    assert_eq!(store.counts(), (0, 1));
}

#[test]
fn group_forget_text_survives_a_crash_and_an_older_outbox_reader() {
    use crate::groups::message_outbox::{GroupOutboxes, Kind as OutKind};

    for point in ["forget_text:after", "forget_text:before"] {
        let w = world_with_members();
        let mut store = w.store();
        let sent = saved(w.send(&mut store, "cancel before hiding"));
        let open = || GroupOutboxes::open(&w.path, w.me.id()).unwrap();
        let mut boxes = open();
        boxes
            .enqueue(
                &w.me,
                w.group,
                sent.id,
                sent.seq,
                OutKind::Message,
                &sent.wire,
                &[node(2)],
                vec![],
                sent.delivery.hops,
                sent.delivery.lifetime_ms,
                T0,
            )
            .unwrap();
        assert!(open().next_work(T0).is_some());
        store.bind_outboxes(Arc::new(Mutex::new(boxes))).unwrap();
        crash::arm(point);
        let result = store.forget_text(&w.path, Clock::default(), sent.id, &[]);
        crash::disarm();
        assert!(result.unwrap_err().to_string().contains("injected crash"));
        drop(store);

        // The previous v1 reader does not recognize a hidden owner stub as a
        // reason to cancel. Open the unchanged outbox format without settling
        // it against history, just as that reader would for this message.
        let mut reopened = open();
        assert!(reopened.next_work(T0).is_none(), "{point}");
        let row = reopened.get(w.group).unwrap().record(&sent.id).unwrap();
        assert!(row.finished() && row.wire(&w.me, w.group).is_err());
        let mut history = w.store();
        assert_eq!(
            history.records[&sent.id].hidden,
            point == "forget_text:after"
        );
        if point == "forget_text:before" {
            history
                .bind_outboxes(Arc::new(Mutex::new(reopened)))
                .unwrap();
            history
                .forget_text(&w.path, Clock::default(), sent.id, &[])
                .unwrap();
            assert!(w.store().records[&sent.id].hidden);
        }
    }
}

#[test]
fn group_forget_text_at_the_stub_limit_persists_a_replay_floor() {
    let w = world_with_members();
    let first = w.say(2, 1, "forget this");
    let second = w.say(2, 2, "hidden second");
    let limits = Limits {
        stubs: 1,
        ..Limits::default()
    };
    let mut store = w.store_with(limits);
    w.take(&mut store, first.wire());
    w.take_with(&mut store, second.wire(), true, Clock::default());
    store
        .forget_text(&w.path, Clock::default(), first.id(), &[])
        .unwrap();
    // The converted stub is already the oldest. No copy of it survives
    // this save, so a replay must be refused by the persisted floor.
    let mut reopened = w.store_with(limits);
    assert_eq!(reopened.counts(), (0, 1));
    assert!(reopened.contains(&second.id()));
    assert_eq!(reopened.watermark(node(2)), Some(1));
    assert_eq!(
        w.take(&mut reopened, first.wire()),
        Intake::Refused(Refusal::Unavailable {
            author: node(2),
            seq: 1
        })
    );
}

// ---- equivocation ----

#[test]
fn two_items_for_one_author_and_seq_are_kept_and_a_third_is_not() {
    let w = world_with_members();
    let one = w.say(2, 1, "one");
    let two = w.say(2, 1, "two");
    let three = w.say(2, 1, "three");
    let mut store = w.store();
    assert_eq!(stored(w.take(&mut store, one.wire())).conflict, None);
    let second = stored(w.take(&mut store, two.wire()));
    let mut ids = [one.id(), two.id()];
    ids.sort_unstable();
    assert_eq!(
        second.conflict,
        Some(Conflict {
            author: node(2),
            seq: 1,
            ids
        })
    );
    assert_eq!(
        w.take(&mut store, three.wire()),
        Intake::ForkIgnored {
            author: node(2),
            seq: 1
        }
    );
    assert!(
        Intake::ForkIgnored {
            author: node(2),
            seq: 1
        }
        .receipt_allowed()
    );
    assert_eq!(store.len(), 2);
    // The two held items are still duplicates, not forks.
    assert!(matches!(
        w.take(&mut store, one.wire()),
        Intake::Duplicate { .. }
    ));
    assert!(matches!(
        w.take(&mut store, two.wire()),
        Intake::Duplicate { .. }
    ));
    assert_eq!(store.len(), 2);
    // A retract with the same (author, seq) as a message is the same kind of conflict.
    let message = w.say(3, 5, "a message");
    stored(w.take(&mut store, message.wire()));
    let retract = w.retract(3, 5, message.id());
    assert!(
        stored(w.take(&mut store, retract.wire()))
            .conflict
            .is_some()
    );
}

// ---- limits, watermarks and the clock ----

#[test]
fn the_message_limit_holds_at_the_bound_and_evicts_the_oldest_over_it() {
    let w = world_with_members();
    let mut store = w.store_with(Limits {
        messages: 3,
        ..Limits::default()
    });
    let messages: Vec<_> = (1..=4)
        .map(|seq| w.say(2, seq, &format!("message {seq}")))
        .collect();
    for message in &messages[..3] {
        stored(w.take(&mut store, message.wire()));
    }
    assert_eq!(store.counts(), (3, 0));
    assert_eq!(store.watermark(node(2)), None, "nothing left, no watermark");
    stored(w.take(&mut store, messages[3].wire()));
    assert_eq!(store.counts(), (3, 0));
    assert!(!store.contains(&messages[0].id()));
    assert_eq!(store.watermark(node(2)), Some(1));
    // A late copy of the evicted message is an unavailable gap, never stored again.
    assert_eq!(
        w.take(&mut store, messages[0].wire()),
        Intake::Refused(Refusal::Unavailable {
            author: node(2),
            seq: 1
        })
    );
    // Held items below the watermark are still duplicates.
    assert!(matches!(
        w.take(&mut store, messages[1].wire()),
        Intake::Duplicate { .. }
    ));
    // Another author has no watermark.
    let other = w.say(3, 1, "other author");
    stored(w.take(&mut store, other.wire()));
    assert_eq!(store.counts(), (3, 0));
    assert_eq!(store.watermark(node(3)), None);
}

#[test]
fn the_stub_limit_holds_at_the_bound_and_evicts_the_oldest_over_it() {
    let w = world_with_members();
    let mut store = w.store_with(Limits {
        stubs: 2,
        ..Limits::default()
    });
    let hidden: Vec<_> = (1..=3).map(|seq| w.say(2, seq, "hidden")).collect();
    for message in &hidden[..2] {
        w.take_with(&mut store, message.wire(), true, Clock::default());
    }
    assert_eq!(store.counts(), (0, 2));
    w.take_with(&mut store, hidden[2].wire(), true, Clock::default());
    assert_eq!(store.counts(), (0, 2));
    assert!(!store.contains(&hidden[0].id()));
    assert_eq!(store.watermark(node(2)), Some(1));
}

#[test]
fn the_default_limits_are_the_decided_ones_and_a_full_store_fits_one_mebibyte() {
    let limits = Limits::default();
    assert_eq!(
        (
            limits.messages,
            limits.stubs,
            limits.bytes,
            limits.retention_ms
        ),
        (256, 256, 1 << 20, 30 * DAY)
    );
    // Eight open branches, so every header carries eight tips, and four seen fingerprints.
    let mut w = World::new();
    let root = w.root();
    for member in 2..=9 {
        w.event_at(1, &[root], add_body(member));
    }
    let tips = w.tips();
    assert_eq!(tips.len(), 8);
    let seen: Vec<MessageFingerprint> = (1..=4).map(|byte| [byte; 16]).collect();
    let text = "é".repeat(MAX_GROUP_TEXT_BYTES / 2);
    let mut store = w.store();
    for seq in 1..=(MAX_MESSAGES + MAX_STUBS) as u64 {
        let message = GroupMessage::sign(
            &identity(2),
            w.gid(),
            seq,
            &seen,
            &tips,
            [seq as u8; 16],
            &text,
        )
        .unwrap();
        let hidden = seq as usize > MAX_MESSAGES;
        stored(w.take_with(&mut store, message.wire(), hidden, Clock::default()));
    }
    assert_eq!(store.counts(), (MAX_MESSAGES, MAX_STUBS));
    assert_eq!(
        store.watermark(node(2)),
        None,
        "at the bounds nothing is evicted"
    );
    assert!(
        store.serialized_len() < MAX_STORE_BYTES * 2 / 3,
        "{} bytes",
        store.serialized_len()
    );
    // One more of each evicts the oldest of its kind.
    let next = (MAX_MESSAGES + MAX_STUBS) as u64 + 1;
    let message =
        GroupMessage::sign(&identity(2), w.gid(), next, &seen, &tips, [9; 16], &text).unwrap();
    stored(w.take(&mut store, message.wire()));
    assert_eq!(store.counts(), (MAX_MESSAGES, MAX_STUBS));
    assert_eq!(store.watermark(node(2)), Some(1));
    let next = next + 1;
    let message =
        GroupMessage::sign(&identity(2), w.gid(), next, &seen, &tips, [9; 16], &text).unwrap();
    w.take_with(&mut store, message.wire(), true, Clock::default());
    assert_eq!(store.counts(), (MAX_MESSAGES, MAX_STUBS));
    assert_eq!(store.watermark(node(2)), Some(MAX_MESSAGES as u64 + 1));
    // The worst case also holds one watermark for every author a membership log can name.
    for author in 0..pathweft_core::group::MAX_EVENTS as u32 {
        let mut bytes = [0xab; 32];
        bytes[..4].copy_from_slice(&author.to_be_bytes());
        store.floors.insert(id_of(bytes), u64::MAX);
    }
    assert!(
        store.serialized_len() <= MAX_STORE_BYTES,
        "{} bytes",
        store.serialized_len()
    );
}

#[test]
fn the_byte_limit_is_always_active_and_evicts_the_oldest() {
    let w = world_with_members();
    let messages: Vec<_> = (1..=5)
        .map(|seq| w.say(2, seq, "the same length"))
        .collect();
    let mut measuring = w.store();
    for message in &messages[..3] {
        stored(w.take(&mut measuring, message.wire()));
    }
    let limit = measuring.serialized_len();
    std::fs::remove_file(&w.path).unwrap();
    let mut store = w.store_with(Limits {
        bytes: limit,
        ..Limits::default()
    });
    for message in &messages {
        stored(w.take(&mut store, message.wire()));
        assert!(store.serialized_len() <= limit);
    }
    // A watermark is part of the file, so the three newest do not quite fit: two remain.
    assert!(store.counts().0 <= 3 && store.counts().0 >= 2);
    assert!(!store.contains(&messages[0].id()));
    assert!(store.contains(&messages[4].id()));
    assert!(w.file_bytes().len() <= limit);
    assert!(store.watermark(node(2)).is_some());
}

#[test]
fn age_pruning_needs_a_set_clock_and_waits_out_the_start_grace() {
    let w = world_with_members();
    let early = w.say(2, 1, "arrived before the clock was set");
    let mut store = w.store();
    let unset = Clock::default();
    stored(w.take_with(&mut store, early.wire(), false, unset));
    assert_eq!(w.entries(&store)[0].received_at_ms, 0);
    let expire = |store: &mut MessageStore, wall: Option<u64>, grace_over: bool| {
        store.expire(&w.path, Clock { wall, grace_over }).unwrap()
    };
    // No clock: nothing expires however long it has been.
    assert_eq!(expire(&mut store, None, true), 0);
    // The clock appears: the unknown age counts from now. Nothing is removed.
    assert_eq!(expire(&mut store, Some(T0), false), 0);
    assert_eq!(w.entries(&w.store())[0].received_at_ms, T0);
    // Inside the 24 hours of running time after a start nothing expires, however old.
    assert_eq!(expire(&mut store, Some(T0 + 365 * DAY), false), 0);
    // After the grace, thirty days less a millisecond is kept and thirty days goes.
    assert_eq!(expire(&mut store, Some(T0 + 30 * DAY - 1), true), 0);
    assert_eq!(store.len(), 1);
    assert_eq!(expire(&mut store, Some(T0 + 30 * DAY), true), 1);
    assert_eq!(store.len(), 0);
    assert_eq!(store.watermark(node(2)), Some(1));
    assert_eq!(w.store().len(), 0);
    // A copy that comes after the record expired is an unavailable gap.
    assert_eq!(
        w.take(&mut store, early.wire()),
        Intake::Refused(Refusal::Unavailable {
            author: node(2),
            seq: 1
        })
    );
    // With no clock the count limit still applies.
    let mut small = w.store_with(Limits {
        messages: 1,
        ..Limits::default()
    });
    let (a, b) = (w.say(3, 1, "a"), w.say(3, 2, "b"));
    stored(w.take(&mut small, a.wire()));
    stored(w.take(&mut small, b.wire()));
    assert_eq!(small.counts(), (1, 0));
    assert_eq!(expire(&mut small, None, true), 0);
}

#[test]
fn an_item_is_stamped_with_the_clock_when_it_is_set() {
    let w = world_with_members();
    let message = w.say(2, 1, "stamped");
    let mut store = w.store();
    let clock = Clock {
        wall: Some(T0),
        grace_over: true,
    };
    stored(w.take_with(&mut store, message.wire(), false, clock));
    assert_eq!(w.entries(&store)[0].received_at_ms, T0);
}

// ---- local send ----

#[test]
fn a_send_allocates_consecutive_sequence_numbers_and_cites_the_graph_tips() {
    let mut w = World::new();
    w.add(2);
    let mut store = w.store();
    let first = saved(w.send(&mut store, "first"));
    assert_eq!(first.seq, 1);
    let first_header = decode(&w, &first.wire);
    assert!(first_header.seen.is_empty());
    assert_eq!(first_header.author, w.me.id());
    assert_eq!(first_header.log_tips, w.tips());
    let second = saved(w.send(&mut store, "second"));
    assert_eq!(second.seq, 2);
    assert_eq!(decode(&w, &second.wire).seen, vec![first.fingerprint]);
    // A peer's reply that cites our second message becomes the only tip.
    let reply = w.message(2, 1, &[second.fingerprint], &w.tips(), "reply");
    stored(w.take(&mut store, reply.wire()));
    let third = saved(w.send(&mut store, "third"));
    assert_eq!(third.seq, 3);
    assert_eq!(
        decode(&w, &third.wire).seen,
        vec![reply.signed().fingerprint()]
    );
    // The copy in the store is the one that was signed.
    let entries = w.entries(&store);
    let own = entries.iter().find(|entry| entry.id == first.id).unwrap();
    assert_eq!(own.text.as_deref(), Some("first"));
    assert_eq!(own.author, w.me.id());
    assert_eq!(store.next_seq(), 4);
}

#[test]
fn more_than_four_tips_keep_the_owners_latest_and_the_smallest_others() {
    let mut w = World::new();
    w.add(2);
    let mut store = w.store();
    let own = saved(w.send(&mut store, "own tip"));
    let mut others = Vec::new();
    for seq in 1..=5 {
        let message = w.say(2, seq, &format!("tip {seq}"));
        others.push(message.signed().fingerprint());
        stored(w.take(&mut store, message.wire()));
    }
    // Six tips: the owner's message and five others, none citing another.
    let next = saved(w.send(&mut store, "cites four"));
    let seen = decode(&w, &next.wire).seen;
    others.sort_unstable();
    let mut expected = vec![own.fingerprint];
    expected.extend(&others[..3]);
    expected.sort_unstable();
    assert_eq!(seen, expected);
    assert_eq!(seen.len(), MAX_SEEN_FOR_TEST);
}

const MAX_SEEN_FOR_TEST: usize = 4;

#[test]
fn bad_text_is_refused_before_a_number_is_used() {
    let mut w = World::new();
    w.add(2);
    let mut store = w.store();
    for text in ["", "a\0b", &"x".repeat(513)] {
        assert!(matches!(
            w.send(&mut store, text),
            Sent::Refused(Refusal::Malformed(_))
        ));
    }
    assert_eq!(store.next_seq(), 1);
    assert!(!w.path.exists());
}

#[test]
fn a_retract_send_needs_authority() {
    let w = world_with_members();
    // Owner 2 is a plain member.
    let mut member = World::as_member(2);
    member.log = Group::default();
    for held in w.log.held.values() {
        let arrival = member.log.next_arrival().unwrap();
        member.log.hold(w.gid(), &held.event, arrival);
    }
    member.group = w.group;
    let mut store = member.store();
    let own = saved(member.send(&mut store, "mine"));
    let theirs = w.say(3, 1, "someone else's");
    stored(member.take(&mut store, theirs.wire()));
    // Another member's message: refused. An unknown message: refused. Their own: saved.
    assert_eq!(
        member.send_retract(&mut store, theirs.id()),
        Sent::Refused(Refusal::NotAuthorised)
    );
    assert_eq!(
        member.send_retract(&mut store, [5; 32]),
        Sent::Refused(Refusal::NotAuthorised)
    );
    assert_eq!(store.next_seq(), 2, "a refusal uses no number");
    let retract = saved(member.send_retract(&mut store, own.id));
    assert_eq!(retract.seq, 2);
    let entries = member.entries(&store);
    let mark = entries
        .iter()
        .find(|entry| entry.id == own.id)
        .unwrap()
        .retracted
        .unwrap();
    assert_eq!(
        (mark.by, mark.by_admin, mark.id),
        (node(2), false, retract.id)
    );

    // The admin retracts anything, including a message not seen yet.
    let mut admin_store = w.store();
    let by_admin = saved(w.send_retract(&mut admin_store, [5; 32]));
    assert_eq!(by_admin.seq, 1);
    assert_eq!(
        w.send_retract(&mut admin_store, [0; 32]),
        Sent::Refused(Refusal::Malformed(MessageError::ZeroTarget))
    );
    // Not a retract of a retract.
    assert_eq!(
        w.send_retract(&mut admin_store, by_admin.id),
        Sent::Refused(Refusal::TargetNotMessage)
    );
}

#[test]
fn a_restart_never_reuses_a_sequence_number() {
    let mut w = World::new();
    w.add(2);
    let mut store = w.store();
    assert_eq!(saved(w.send(&mut store, "one")).seq, 1);
    assert_eq!(saved(w.send(&mut store, "two")).seq, 2);
    drop(store);
    let mut store = w.store();
    assert_eq!(store.next_seq(), 3);
    assert_eq!(saved(w.send(&mut store, "three")).seq, 3);
    // An item of the owner's own that a peer returns after a lost store moves the counter on.
    let lost = GroupMessage::sign(&w.me, w.gid(), 10, &[], &w.tips(), [1; 16], "returned").unwrap();
    stored(w.take(&mut store, lost.wire()));
    assert_eq!(store.next_seq(), 11);
    assert_eq!(saved(w.send(&mut store, "after")).seq, 11);
}

fn crashed(result: Result<Sent>) {
    let error = result.unwrap_err().to_string();
    assert!(error.contains("injected crash"), "{error}");
}

#[test]
fn a_crash_at_each_commit_boundary_loses_at_most_a_number_and_never_reports_a_partial_send() {
    let send = |w: &World, store: &mut MessageStore| {
        w.run(Clock::default(), false, |env| {
            store.send_message(&w.path, env, [7; 16], "text")
        })
    };
    let mut w = World::new();
    w.add(2);

    // Before the sequence number is written: nothing changed.
    let mut store = w.store();
    crash::arm("seq:before");
    crashed(send(&w, &mut store));
    crash::disarm();
    assert!(!w.path.exists());
    assert_eq!(saved(w.send(&mut w.store(), "retry")).seq, 1);
    std::fs::remove_file(&w.path).unwrap();

    // After the number is written, before anything is signed or saved: a gap, no item.
    let mut store = w.store();
    crash::arm("seq:after");
    crashed(send(&w, &mut store));
    crash::disarm();
    drop(store);
    let mut store = w.store();
    assert_eq!(store.next_seq(), 2);
    assert_eq!(store.len(), 0);
    assert_eq!(store.reserved_unused(), vec![1]);
    assert_eq!(saved(w.send(&mut store, "after the gap")).seq, 2);
    std::fs::remove_file(&w.path).unwrap();

    // Before the item is written: the number is spent, there is no item, the caller got an error.
    let mut store = w.store();
    crash::arm("item:before");
    crashed(send(&w, &mut store));
    crash::disarm();
    drop(store);
    let mut store = w.store();
    assert_eq!((store.next_seq(), store.len()), (2, 0));
    assert_eq!(saved(w.send(&mut store, "next")).seq, 2);
    std::fs::remove_file(&w.path).unwrap();

    // After the item is written but before the caller was told: the item is whole.
    let mut store = w.store();
    crash::arm("item:after");
    crashed(send(&w, &mut store));
    crash::disarm();
    drop(store);
    let mut store = w.store();
    assert_eq!((store.next_seq(), store.len()), (2, 1));
    let entries = w.entries(&store);
    assert_eq!(entries[0].text.as_deref(), Some("text"));
    assert_eq!(entries[0].seq, 1);
    assert_eq!(saved(w.send(&mut store, "again")).seq, 2);
}

#[test]
fn a_crash_around_an_intake_write_is_safe_to_repeat() {
    let mut w = World::new();
    w.add(2);
    let message = w.say(2, 1, "intake");
    // Before the write: nothing is stored, the copy can come again.
    let mut store = w.store();
    crash::arm("intake:before");
    let error = w
        .run(Clock::default(), false, |env| {
            store.intake(&w.path, env, message.wire())
        })
        .unwrap_err();
    crash::disarm();
    assert!(error.to_string().contains("injected crash"));
    assert!(!w.path.exists());
    assert_eq!(store.len(), 0, "the failed write left the store as it was");
    // After the write: stored; the repeat is a duplicate and gets a receipt.
    crash::arm("intake:after");
    let error = w
        .run(Clock::default(), false, |env| {
            store.intake(&w.path, env, message.wire())
        })
        .unwrap_err();
    crash::disarm();
    assert!(error.to_string().contains("injected crash"));
    drop(store);
    let mut store = w.store();
    assert_eq!(
        w.take(&mut store, message.wire()),
        Intake::Duplicate { id: message.id() }
    );
}

/// Received data keeps the membership-file policy: a write that replaced the file but failed its
/// folder sync counts as saved, so the copy is not asked for again.
#[test]
fn an_intake_write_that_fails_after_its_rename_counts_as_saved() {
    let mut w = World::new();
    w.add(2);
    let mut store = w.store();
    let reply = w.say(2, 1, "also kept");
    storage::fail_after_rename::arm(&w.path);
    let outcome = w.take(&mut store, reply.wire());
    storage::fail_after_rename::disarm(&w.path);
    stored(outcome);
    assert!(store.contains(&reply.id()));
    let again = w.store();
    assert_eq!(again.len(), 1);
    assert!(again.contains(&reply.id()));
}

fn send_result(w: &World, store: &mut MessageStore, text: &str) -> Result<Sent> {
    w.run(Clock::default(), false, |env| {
        store.send_message(&w.path, env, [7; 16], text)
    })
}

/// A sequence number is only released once the file that reserves it is durable: when the
/// folder sync fails after the rename the send fails, nothing is signed, and the number (written
/// ahead, so it is lost, never reused) is not handed out again after a reopen either.
#[test]
fn a_reservation_whose_folder_sync_fails_is_not_saved_and_releases_nothing() {
    let mut w = World::new();
    w.add(2);
    let mut store = w.store();
    storage::fail_after_rename::arm(&w.path);
    let failed = send_result(&w, &mut store, "never released");
    storage::fail_after_rename::disarm(&w.path);
    assert!(failed.is_err(), "{failed:?}");
    // The in-memory store did not move: the same number is still next, no record was added.
    assert_eq!(store.next_seq(), 1);
    assert_eq!(store.len(), 0);
    // The file did take the reservation, so a restart skips seq 1 and never reuses it.
    let mut reopened = w.store();
    assert_eq!(reopened.next_seq(), 2);
    let sent = saved(w.send(&mut reopened, "second try"));
    assert_eq!(sent.seq, 2);
    assert_eq!(w.store().next_seq(), 3);
}

/// The same for the item itself: reservation durable, item write fails its folder sync, the send
/// reports an error and returns no wire. The node opens the store afresh for every call, so the
/// test does too. The unreleased item may be in the file (the rename took effect), as after a crash
/// right after the write (`item:after`); its number is spent either way and the next send takes a
/// later one.
#[test]
fn an_item_whose_folder_sync_fails_is_not_saved_and_its_number_is_never_reused() {
    let mut w = World::new();
    w.add(2);
    let mut store = w.store();
    storage::fail_after_rename::arm_after(&w.path, 1);
    let failed = send_result(&w, &mut store, "lost on the way");
    storage::fail_after_rename::disarm(&w.path);
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(store.len(), 0, "the item is not adopted in memory");
    drop(store);
    let mut reopened = w.store();
    assert_eq!(reopened.next_seq(), 2);
    assert_eq!(reopened.len(), 1, "the unreleased item is in the file");
    let next = saved(w.send(&mut reopened, "next"));
    assert_eq!(next.seq, 2);
    let reopened = w.store();
    assert_eq!(reopened.next_seq(), 3);
    // No two stored items share a number.
    let seqs: Vec<u64> = w.entries(&reopened).iter().map(|entry| entry.seq).collect();
    assert_eq!(seqs, [1, 2]);
}

/// A retract's reservation and item are held to the same rule.
#[test]
fn a_retract_whose_folder_sync_fails_is_not_saved() {
    let mut w = World::new();
    w.add(2);
    let mut store = w.store();
    let message = saved(w.send(&mut store, "to retract"));
    storage::fail_after_rename::arm_after(&w.path, 1);
    let failed = w.run(Clock::default(), false, |env| {
        store.send_retract(&w.path, env, message.id)
    });
    storage::fail_after_rename::disarm(&w.path);
    assert!(failed.is_err(), "{failed:?}");
    drop(store);
    let mut reopened = w.store();
    assert_eq!(reopened.next_seq(), 3);
    let retract = saved(w.send_retract(&mut reopened, message.id));
    assert_eq!(retract.seq, 3);
    let seqs: Vec<u64> = w
        .entries(&w.store())
        .iter()
        .map(|entry| entry.seq)
        .collect();
    assert_eq!(seqs, [1, 2, 3]);
}

#[test]
fn an_interrupted_write_leaves_only_a_temporary_file_that_the_next_save_replaces() {
    let mut w = World::new();
    w.add(2);
    let mut store = w.store();
    saved(w.send(&mut store, "whole"));
    let temporary = storage::temporary_path(&w.path, w.me.id());
    std::fs::write(&temporary, b"half a write").unwrap();
    std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600)).unwrap();
    // The store itself is whole and readable.
    assert_eq!(w.store().len(), 1);
    saved(w.send(&mut store, "next"));
    assert!(!temporary.exists());
    assert_eq!(w.store().len(), 2);
}

// ---- file safety ----

fn two_message_store() -> (World, MessageStore) {
    let mut w = World::new();
    w.add(2);
    let mut store = w.store();
    saved(w.send(&mut store, "own message"));
    let message = w.say(2, 1, "peer message");
    stored(w.take(&mut store, message.wire()));
    (w, store)
}

#[test]
fn a_store_that_is_not_safe_to_read_is_refused_and_left_untouched() {
    let (w, store) = two_message_store();
    drop(store);
    let original = w.file_bytes();
    let open = |w: &World| MessageStore::open(&w.path, w.me.id(), w.group, Limits::default());
    let error = |result: Result<MessageStore>| format!("{:#}", result.err().unwrap());

    // Loose permissions.
    std::fs::set_permissions(&w.path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(error(open(&w)).contains("private"));
    std::fs::set_permissions(&w.path, std::fs::Permissions::from_mode(0o600)).unwrap();

    // A symlink, even to a good copy.
    let copy = w.path.with_extension("copy");
    std::fs::rename(&w.path, &copy).unwrap();
    symlink(&copy, &w.path).unwrap();
    assert!(error(open(&w)).contains("regular file"));
    std::fs::remove_file(&w.path).unwrap();
    std::fs::rename(&copy, &w.path).unwrap();

    // Another owner, another group.
    let foreign = MessageStore::open(&w.path, identity(9).id(), w.group, Limits::default());
    assert!(error(foreign).contains("different owner or group"));
    let other_group = MessageStore::open(&w.path, w.me.id(), id_of([0x44; 32]), Limits::default());
    assert!(error(other_group).contains("different owner or group"));

    // A file past its size bound.
    let small = Limits {
        bytes: original.len() - 1,
        ..Limits::default()
    };
    assert!(error(MessageStore::open(&w.path, w.me.id(), w.group, small)).contains("size limit"));

    // Edits: unknown version, unknown field, garbage, a reused sequence number.
    let edit = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut value = w.file_json();
        change(&mut value);
        std::fs::write(&w.path, serde_json::to_vec(&value).unwrap()).unwrap();
    };
    edit(&|value| value["version"] = 99.into());
    assert!(error(open(&w)).contains("version"));
    edit(&|value| value["extra"] = 1.into());
    assert!(error(open(&w)).contains("invalid private state"));
    std::fs::write(&w.path, original.clone()).unwrap();
    edit(&|value| value["next_seq"] = 1.into());
    assert!(error(open(&w)).contains("reuses a sequence number"));
    std::fs::write(&w.path, b"not json").unwrap();
    assert!(error(open(&w)).contains("invalid private state"));
    assert_eq!(
        std::fs::read(&w.path).unwrap(),
        b"not json",
        "never cleared"
    );
    std::fs::write(&w.path, original).unwrap();
    assert_eq!(open(&w).unwrap().len(), 2);
}

/// The arrival counter never wraps: a file whose newest arrival is the largest number is
/// refused, one just below it opens and the next item reports the exhausted counter.
#[test]
fn an_arrival_counter_that_would_overflow_refuses_the_file_or_the_insert() {
    let (w, store) = two_message_store();
    drop(store);
    let original = w.file_json();
    let open = |arrival: u64| {
        let mut value = original.clone();
        value["records"][0]["arrival"] = arrival.into();
        value["records"][1]["arrival"] = 1.into();
        std::fs::write(&w.path, serde_json::to_vec(&value).unwrap()).unwrap();
        MessageStore::open(&w.path, w.me.id(), w.group, Limits::default())
    };
    let refused = open(u64::MAX).err().unwrap();
    assert!(format!("{refused:#}").contains("arrival counter would overflow"));
    // One below the top still opens, but its next insert has no number left.
    let mut store = open(u64::MAX - 1).unwrap();
    let sent = w.run(Clock::default(), false, |env| {
        store.send_message(&w.path, env, [7; 16], "no room")
    });
    assert!(format!("{:#}", sent.unwrap_err()).contains("arrival counter exhausted"));
    // Only the reservation was written (a number is lost, never reused); no item was added.
    assert_eq!(store.len(), 2);
    assert_eq!(w.store().len(), 2);
}

/// The watermark table holds at most `MAX_EVENTS` authors (a file with more is refused). When a
/// new author's record leaves a full table, the lowest watermark goes and the new one is kept.
#[test]
fn the_watermark_table_is_bounded_and_evict_drops_the_lowest_when_full() {
    let w = world_with_members();
    let mut store = w.store();
    let message = w.say(2, 7, "to evict");
    stored(w.take(&mut store, message.wire()));
    // Fill the table to its bound with other authors; node(9)'s mark is the lowest.
    store.floors.clear();
    for n in 0..MAX_EVENTS as u64 {
        let mut bytes = [0xA0_u8; 32];
        bytes[..8].copy_from_slice(&n.to_be_bytes());
        store
            .floors
            .insert(id_of(bytes), if n == 0 { 1 } else { 100 + n });
    }
    assert_eq!(store.floors.len(), MAX_EVENTS);
    let lowest = *store
        .floors
        .iter()
        .min_by_key(|(_, floor)| **floor)
        .unwrap()
        .0;
    store.evict(message.id());
    assert_eq!(store.floors.len(), MAX_EVENTS, "the bound holds");
    assert!(
        !store.floors.contains_key(&lowest),
        "the lowest mark made room"
    );
    assert_eq!(store.watermark(node(2)), Some(7));
    // A new floor for an author who already has one never evicts anybody.
    let again = w.say(2, 9, "second");
    stored(w.take(&mut store, again.wire()));
    let before: BTreeSet<NodeId> = store.floors.keys().copied().collect();
    store.evict(again.id());
    assert_eq!(
        store.floors.keys().copied().collect::<BTreeSet<_>>(),
        before
    );
    assert_eq!(store.watermark(node(2)), Some(9));
    // The file refuses a table over the bound.
    let (w, store) = two_message_store();
    drop(store);
    let mut value = w.file_json();
    let floors: serde_json::Map<String, serde_json::Value> = (0..=MAX_EVENTS as u64)
        .map(|n| {
            let mut bytes = [0xB0_u8; 32];
            bytes[..8].copy_from_slice(&n.to_be_bytes());
            (id_of(bytes).to_string(), 1.into())
        })
        .collect();
    value["floors"] = floors.into();
    std::fs::write(&w.path, serde_json::to_vec(&value).unwrap()).unwrap();
    let error = MessageStore::open(&w.path, w.me.id(), w.group, Limits::default())
        .err()
        .unwrap();
    assert!(format!("{error:#}").contains("watermarks"));
}

#[test]
fn records_that_break_the_rules_of_the_store_are_refused() {
    let (w, store) = two_message_store();
    drop(store);
    let original = w.file_json();
    let open = |value: &serde_json::Value| {
        std::fs::write(&w.path, serde_json::to_vec(value).unwrap()).unwrap();
        format!(
            "{:#}",
            MessageStore::open(&w.path, w.me.id(), w.group, Limits::default())
                .err()
                .unwrap()
        )
    };
    let mut value = original.clone();
    value["records"][0]["kind"] = "stub".into();
    assert!(open(&value).contains("keeps no text"));
    let mut value = original.clone();
    value["records"][1]["sealed"] = "AAAA".into();
    assert!(open(&value).contains("invalid saved group message size"));
    let mut value = original.clone();
    value["records"][1]
        .as_object_mut()
        .unwrap()
        .remove("sealed");
    assert!(open(&value).contains("message without text"));
    let mut value = original.clone();
    let duplicate = value["records"][0].clone();
    value["records"].as_array_mut().unwrap().push(duplicate);
    assert!(open(&value).contains("duplicate"));
    let mut value = original.clone();
    value["records"][0]["signed"] = "AAAA".into();
    assert!(!open(&value).is_empty());
    let mut value = original.clone();
    value["floors"] = serde_json::json!({ node(2).to_string(): 0 });
    assert!(open(&value).contains("watermarks"));
    // A store over a limit it was written under is refused rather than trimmed.
    std::fs::write(&w.path, serde_json::to_vec(&original).unwrap()).unwrap();
    let tight = Limits {
        messages: 1,
        ..Limits::default()
    };
    assert!(
        MessageStore::open(&w.path, w.me.id(), w.group, tight)
            .err()
            .unwrap()
            .to_string()
            .contains("over its limits")
    );
}

#[test]
fn sealed_text_is_bound_to_its_group_and_message() {
    let (w, store) = two_message_store();
    drop(store);
    // Swap the sealed blobs of the two messages: each fails authentication where it sits.
    let mut value = w.file_json();
    let (first, second) = (
        value["records"][0]["sealed"].clone(),
        value["records"][1]["sealed"].clone(),
    );
    value["records"][0]["sealed"] = second;
    value["records"][1]["sealed"] = first;
    std::fs::write(&w.path, serde_json::to_vec(&value).unwrap()).unwrap();
    let store = w.store();
    let error = store.entries(&w.me).err().unwrap().to_string();
    assert!(error.contains("failed authentication"), "{error}");
    // Another identity cannot open them either.
    let (w, store) = two_message_store();
    assert!(store.entries(&identity(9)).is_err());
    drop(store);
    // The same sealed bytes for another group fail too: the label names the group.
    let message = w.say(2, 7, "label check");
    let sealed = seal(&w.me, w.group, &message).unwrap();
    assert!(
        w.me.open_at_rest(&label(id_of([0x55; 32]), message.id()), &sealed)
            .is_err()
    );
    assert!(
        w.me.open_at_rest(&label(w.group, message.id()), &sealed)
            .is_ok()
    );
}

#[test]
fn a_hidden_stub_record_holds_exactly_the_signed_header_and_no_text() {
    // The record of a hidden stub is exactly the signed bytes (base64) and nothing about the text.
    let mut w = World::new();
    w.add(2);
    let message = w.say(2, 1, "text that must not appear");
    let mut store = w.store();
    w.take_with(&mut store, message.wire(), true, Clock::default());
    let file = w.file_json();
    let record = &file["records"][0];
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    assert_eq!(
        STANDARD.decode(record["signed"].as_str().unwrap()).unwrap(),
        message.stub().bytes()
    );
    assert_eq!(file["version"], storage::version::GROUP_MESSAGES);
    assert_eq!(file["next_seq"], 1);
    assert_eq!(record["arrival"], 1);
    let HeaderBody::Message { text_commit } = message.signed().header().body else {
        unreachable!()
    };
    assert_ne!(text_commit, [0; 32]);
}

#[test]
fn a_crash_around_an_expiry_write_is_safe_to_repeat() {
    let mut w = World::new();
    w.add(2);
    let message = w.say(2, 1, "old");
    let mut store = w.store();
    let clock = Clock {
        wall: Some(T0),
        grace_over: true,
    };
    stored(w.take_with(&mut store, message.wire(), false, clock));
    let before = w.file_bytes();
    let due = Clock {
        wall: Some(T0 + 30 * DAY),
        grace_over: true,
    };
    // Before the write: nothing changed, on disk or in memory.
    crash::arm("prune:before");
    let error = store.expire(&w.path, due).unwrap_err();
    crash::disarm();
    assert!(error.to_string().contains("injected crash"));
    assert_eq!(w.file_bytes(), before);
    assert_eq!(store.len(), 1);
    // After the write: the record is gone and the watermark is set, even though the caller
    // was told it failed; a repeat finds nothing to do.
    crash::arm("prune:after");
    let error = store.expire(&w.path, due).unwrap_err();
    crash::disarm();
    assert!(error.to_string().contains("injected crash"));
    drop(store);
    let mut store = w.store();
    assert_eq!(store.len(), 0);
    assert_eq!(store.watermark(node(2)), Some(1));
    assert_eq!(store.expire(&w.path, due).unwrap(), 0);
}

/// E-7 step 2, tip selection (spec §13): events a removed admin signs from the history before
/// its removal are locally valid, rejected, held and handed on in catch-up, so they are cheap to
/// plant; they must not stop a send. Events that are not locally valid are held and handed on
/// too.
#[test]
fn rejected_and_invalid_leaves_are_held_and_forwarded_but_never_block_a_send() {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use pathweft_core::Payload;
    let mut w = World::new();
    for member in [2, 3] {
        w.add(member);
        w.event(1, EventBody::Promote(node(member)));
    }
    let past = w.parents();
    let removal = w.event(3, EventBody::Remove(node(2)));
    let mut planted = Vec::new();
    // Nine adds by the removed admin from the history before its removal: locally valid, rejected.
    for member in 10..19u8 {
        let event = Event::sign(&identity(2), w.gid(), &past, add_body(member)).unwrap();
        let arrival = w.log.next_arrival().unwrap();
        let (verdict, _) = w.log.hold(w.gid(), &event, arrival);
        assert_eq!(
            verdict, "rejected",
            "locally valid, then attacked by the removal"
        );
        planted.push(event);
    }
    // Nine more that cite the removal itself: the author is no member in its own past, so they
    // are not locally valid ("invalid").
    for member in 20..29u8 {
        let event = Event::sign(&identity(2), w.gid(), &[removal.id()], add_body(member)).unwrap();
        let arrival = w.log.next_arrival().unwrap();
        let (verdict, _) = w.log.hold(w.gid(), &event, arrival);
        assert_eq!(verdict, "invalid");
        planted.push(event);
    }
    assert!(
        planted
            .iter()
            .all(|event| w.log.held.contains_key(&event.id()))
    );
    // Handed on: a peer that holds only the create event is sent them all (a page at a time).
    let mut got = BTreeSet::new();
    let mut after = [0; 32];
    for _ in 0..8 {
        let summary = Payload::GroupHave {
            group_id: w.group,
            tips: vec![w.group],
            count: 1,
            digest: [1; 32],
            version_hint: 1,
            after,
        };
        let answer = w.log.answer(w.group, &summary, None, &[]);
        for wire in answer["events"].as_array().unwrap() {
            let bytes = URL_SAFE_NO_PAD.decode(wire.as_str().unwrap()).unwrap();
            let event = Event::decode(&bytes).unwrap();
            after = event.id();
            got.insert(event.id());
        }
    }
    for event in &planted {
        assert!(got.contains(&event.id()), "forwarded in catch-up");
    }
    // The old rule would have cited every childless held event: 18 of them.
    let history = History::new(w.log.held.values().map(|held| &held.event));
    assert_eq!(history.childless().len(), 18);
    // The send cites the removal only.
    let mut store = w.store();
    let first = saved(w.send(&mut store, "still works"));
    assert_eq!(decode(&w, &first.wire).log_tips, vec![prefix(&removal)]);
}

/// A shield that has to be cited is cited, and nine rejected leaves beside it are not.
#[test]
fn a_shielding_rejected_senior_is_cited_through_the_node() {
    let mut w = World::new();
    for member in [2, 3] {
        w.add(member);
        w.event(1, EventBody::Promote(node(member)));
    }
    let past = w.parents();
    let hold = |w: &mut World, signer: u8, parents: &[EventId], body: EventBody| {
        let event = Event::sign(&identity(signer), w.gid(), parents, body).unwrap();
        let arrival = w.log.next_arrival().unwrap();
        w.log.hold(w.gid(), &event, arrival);
        event
    };
    let x = hold(&mut w, 1, &past, add_body(4));
    let senior = hold(&mut w, 1, &[x.id()], EventBody::Remove(node(2)));
    let junior = hold(&mut w, 2, &past, EventBody::Remove(node(1)));
    let other = hold(&mut w, 3, &[x.id()], EventBody::Remove(node(1)));
    for member in 20..29u8 {
        let event = Event::sign(&identity(1), w.gid(), &[x.id()], add_body(member)).unwrap();
        let arrival = w.log.next_arrival().unwrap();
        w.log.hold(w.gid(), &event, arrival);
    }
    assert!(w.log.resolution.rejected.contains_key(&senior.id()));
    let mut expected = vec![prefix(&other), prefix(&junior), prefix(&senior)];
    expected.sort_unstable();
    assert_eq!(w.tips(), expected);
    // Member 3 (an admin who still belongs) sends.
    let w3 = World {
        me: identity(3),
        ..w
    };
    let mut store = w3.store();
    let sent = saved(w3.send(&mut store, "after the duel"));
    assert_eq!(decode(&w3, &sent.wire).log_tips, expected);
}

/// The residual (spec §13): a rogue admin's eight forks, each needing its own late rejected
/// event, plus the honest change that joins the accepted branches, would need nine tips. The send
/// waits, writes nothing and uses no sequence number; the honest change that follows cites
/// accepted events only, so it cannot clear it.
#[test]
fn eight_needed_shields_defer_a_send_with_a_distinct_reason() {
    let mut w = World::as_member(3);
    for member in [2, 3] {
        w.add(member);
        w.event(1, EventBody::Promote(node(member)));
    }
    let past = w.parents();
    let hold = |w: &mut World, signer: u8, parents: &[EventId], body: EventBody| {
        let mut parents = parents.to_vec();
        parents.sort_unstable();
        let event = Event::sign(&identity(signer), w.gid(), &parents, body).unwrap();
        let arrival = w.log.next_arrival().unwrap();
        w.log.hold(w.gid(), &event, arrival);
        event
    };
    let forks: Vec<Event> = (0..8u8)
        .map(|i| hold(&mut w, 1, &past, add_body(10 + i)))
        .collect();
    let fork_ids: Vec<EventId> = forks.iter().map(Event::id).collect();
    let junior = hold(&mut w, 2, &past, EventBody::Remove(node(1)));
    let other = hold(&mut w, 3, &fork_ids, EventBody::Remove(node(1)));
    for fork in &forks {
        hold(&mut w, 1, &[fork.id()], EventBody::Remove(node(2)));
    }
    hold(&mut w, 3, &[junior.id(), other.id()], add_body(60));
    let mut store = w.store();
    assert_eq!(
        w.send(&mut store, "stuck"),
        Sent::Deferred(Deferral::NoEquivalentTips)
    );
    assert!(!w.path.exists(), "a deferral writes nothing");
    assert_eq!(store.next_seq(), 1, "a deferral uses no sequence number");
    // An honest change cites accepted events only.
    let parents = w.parents();
    assert!(
        parents
            .iter()
            .all(|id| w.log.resolution.accepted.contains(id))
    );
}

/// Third review item 1 (group side): a second text whose wall clock is only a millisecond
/// later is stamped after every part of the first, never interleaved with them.
#[test]
fn a_second_group_text_a_millisecond_later_is_stamped_after_the_first() {
    let w = world_with_members();
    let mut store = w.store();
    let at = |wall| Clock {
        wall: Some(wall),
        grace_over: false,
    };
    let send_at = |store: &mut MessageStore, wall: u64, texts: &[&str]| {
        let owned: Vec<String> = texts.iter().map(|text| (*text).to_owned()).collect();
        w.run(at(wall), false, |env| {
            match store
                .send_texts(&w.path, env, &owned, DeliveryBudget::default(), 0)
                .unwrap()
            {
                Many::Saved(saveds) => saveds,
                _ => panic!("the send must save"),
            }
        })
    };
    let first = send_at(&mut store, T0, &["one part one", "one part two"]);
    let second = send_at(&mut store, T0 + 1, &["two part one", "two part two"]);
    let times: Vec<u64> = w
        .entries(&store)
        .iter()
        .filter(|entry| entry.author == w.me.id())
        .map(|entry| entry.received_at_ms)
        .collect();
    let first_times: Vec<u64> = first.iter().map(|saved| saved.received_at_ms).collect();
    let second_times: Vec<u64> = second.iter().map(|saved| saved.received_at_ms).collect();
    assert!(
        second_times
            .iter()
            .all(|time| time > first_times.iter().max().unwrap()),
        "the second text stamps after the first: {first_times:?} then {second_times:?}"
    );
    assert_eq!(times.len(), 4);
}
