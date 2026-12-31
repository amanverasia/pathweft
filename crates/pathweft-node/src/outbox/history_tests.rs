//! E-49: the person's finished messages leave the outbox for the history and stay in the chat.
use super::*;
use std::fs;

const HOUR: u64 = 60 * 60 * 1000;

struct Fixture {
    root: PathBuf,
    owner: Identity,
    contacts: HashMap<NodeId, PublicKey>,
    outbox: Outbox,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new(contacts: &[&Identity]) -> Self {
        let root = std::env::temp_dir().join(format!("pw-outbox-history-{}", Uuid::new_v4()));
        let owner = Identity::generate().unwrap();
        let contacts = contacts.iter().map(|c| (c.id(), c.public_key()));
        let outbox = Self::open(&root, &owner);
        Self {
            root,
            contacts: contacts.collect(),
            owner,
            outbox,
        }
    }

    fn open(root: &Path, owner: &Identity) -> Outbox {
        let mut outbox = Outbox::open(root.join("outbox.json"), owner.id(), 1).unwrap();
        outbox.keep_history(root.join("history")).unwrap();
        outbox
    }

    fn restart(&mut self) {
        self.outbox = Self::open(&self.root, &self.owner);
    }

    fn file(&self, contact: &Identity) -> PathBuf {
        self.root
            .join("history")
            .join(format!("{}.json", contact.id()))
    }

    /// Write `text` to `to`, as a chat does: first make room, then save it.
    fn queue(&mut self, to: &Identity, text: &str) -> Uuid {
        self.make_room(1);
        let text = text.to_owned();
        let payload = Payload::Text {
            sent_at_ms: 0,
            reply: None,
            text,
        };
        let packet = self.owner.seal(to.public_key(), payload).unwrap();
        let id = packet.id;
        self.outbox.enqueue(packet, HOUR, 1).unwrap();
        id
    }

    fn make_room(&mut self, now: u64) {
        let moved = self.outbox.move_finished(&self.owner, &self.contacts, now);
        moved.unwrap();
    }

    fn deliver(&mut self, id: Uuid, to: &Identity) {
        self.outbox.attempt(id, 1, None).unwrap();
        assert!(self.outbox.begin_transmission(id, 1).unwrap());
        let receipt = Uuid::new_v4();
        assert!(self.outbox.confirm(id, to.id(), receipt).unwrap());
    }

    fn texts(&self, to: &Identity) -> Vec<(String, DeliveryState)> {
        let rows: Vec<_> = self.outbox.personal_index().unwrap().collect();
        rows.into_iter()
            .filter(|row| row.contact == to.id())
            .map(|row| {
                let text = self
                    .outbox
                    .personal_text(&self.owner, to.public_key(), row.id);
                (text.unwrap(), row.state)
            })
            .collect()
    }
}

#[test]
fn delivered_messages_make_room_and_stay_in_the_chat() {
    let (ann, bob) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let mut f = Fixture::new(&[&ann, &bob]);
    let waiting = f.queue(&ann, "still waiting");
    for n in 0..100 {
        for (who, name) in [(&ann, "ann"), (&bob, "bob")] {
            let id = f.queue(who, &format!("{name} {n}"));
            f.deliver(id, who);
            let entries = f.outbox.document.entries.len();
            assert!(entries <= FINISHED_MOVE_AT + 1, "{entries} entries");
        }
    }
    for _ in 0..2 {
        let bobs = (0..100).map(|n| (format!("bob {n}"), DeliveryState::Delivered));
        assert_eq!(f.texts(&bob), bobs.collect::<Vec<_>>());
        let anns = f.texts(&ann);
        assert_eq!(anns.len(), 101);
        assert!(anns.contains(&("still waiting".into(), DeliveryState::Queued)));
        let sent = anns.iter().filter(|(_, s)| *s == DeliveryState::Delivered);
        let sent: Vec<_> = sent.map(|(text, _)| text.clone()).collect();
        assert_eq!(
            sent,
            (0..100).map(|n| format!("ann {n}")).collect::<Vec<_>>()
        );
        f.restart();
    }
    assert!(!fs::read_to_string(f.file(&ann)).unwrap().contains("ann "));
    let entries = &f.outbox.document.entries;
    assert!(entries.iter().any(|entry| entry.packet.id == waiting));
}

#[test]
fn a_receipt_still_counts_as_heard_from_when_its_text_is_in_the_history() {
    let (ann, bob) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let mut f = Fixture::new(&[&ann, &bob]);
    let first = f.queue(&ann, "early");
    f.deliver(first, &ann);
    for n in 0..100 {
        let id = f.queue(&bob, &format!("bob {n}"));
        f.deliver(id, &bob);
    }
    let entries = &f.outbox.document.entries;
    assert!(entries.iter().all(|entry| entry.packet.id != first));
    assert!(f.outbox.contact_last_confirmed_ms().contains_key(&ann.id()));
}

#[test]
fn only_finished_texts_of_the_person_move() {
    let ann = Identity::generate().unwrap();
    let stranger = Identity::generate().unwrap();
    let mut f = Fixture::new(&[&ann]);
    // An app's finished entries, and texts whose key is not pinned any more, stay where they are.
    let channel: AppChannel = "org.example.app".parse().unwrap();
    for _ in 0..APP_OUTBOX_PER_APP {
        let text = "for an app".into();
        let payload = Payload::AppText {
            sent_at_ms: 0,
            channel: channel.clone(),
            text,
        };
        let packet = f.owner.seal(ann.public_key(), payload).unwrap();
        let id = packet.id;
        let saved = f.outbox.enqueue_app(packet, channel.clone(), HOUR, 1);
        saved.unwrap();
        f.deliver(id, &ann);
    }
    for n in 0..4 {
        let id = f.queue(&stranger, &format!("stranger {n}"));
        f.deliver(id, &stranger);
    }
    let expiring: Vec<_> = (0..20).map(|n| f.queue(&ann, &n.to_string())).collect();
    f.make_room(1);
    assert!(!f.file(&ann).exists(), "waiting messages do not move");
    // Their hour is over: they count as finished, and they are still in the chat.
    f.outbox.ready(2 * HOUR).unwrap();
    f.make_room(2 * HOUR);
    let left = &f.outbox.document.entries;
    assert!(
        expiring
            .iter()
            .filter(|id| left.iter().any(|e| e.packet.id == **id))
            .count()
            <= FINISHED_KEEP
    );
    assert_eq!(
        left.iter().filter(|e| e.channel.is_some()).count(),
        APP_OUTBOX_PER_APP
    );
    assert_eq!(f.texts(&stranger).len(), 4);
    let anns: Vec<_> = f.texts(&ann).into_iter().map(|(text, _)| text).collect();
    assert_eq!(anns, (0..20).map(|n| n.to_string()).collect::<Vec<_>>());
}

/// D-54: a message may wait for 7 days, and it is tried twice a minute. A phone must not write to
/// its storage each time.
#[test]
fn a_try_in_vain_is_not_saved() {
    let ann = Identity::generate().unwrap();
    let mut f = Fixture::new(&[&ann]);
    let id = f.queue(&ann, "hello");
    let file = |f: &Fixture| fs::read(&f.outbox.path).unwrap();
    let row = |f: &Fixture| f.outbox.list()["entries"][0].clone();
    let no_way = Some(Failure::NoRoute);
    let saved = file(&f);
    for n in 1..=10 {
        f.outbox.attempt(id, n * 30_000, no_way).unwrap();
    }
    assert_eq!(row(&f)["attempts"], 10);
    assert!(f.outbox.ready(329_999).unwrap().is_none(), "it pauses");
    assert_eq!(f.outbox.contact_reached(ann.id(), 301_000).unwrap(), 1);
    assert!(f.outbox.ready(301_000).unwrap().is_some());
    assert!(
        file(&f) == saved,
        "nothing happened that a restart must know"
    );
    f.restart();
    assert_eq!(row(&f)["attempts"], 0);
    assert!(f.outbox.ready(1).unwrap().is_some(), "due at once");
    // Before its first byte leaves it is saved, with the tries so far.
    f.outbox.attempt(id, 1, no_way).unwrap();
    f.outbox.attempt(id, 2000, None).unwrap();
    assert!(f.outbox.begin_transmission(id, 2000).unwrap());
    f.restart();
    let row_now = row(&f);
    assert_eq!(
        (&row_now["attempts"], &row_now["state"]),
        (&json!(2), &json!("unconfirmed"))
    );
    // The same for the search for its receipt.
    let saved = file(&f);
    assert!(f.outbox.query_attempt(id, 3000, no_way).unwrap());
    assert!(f.outbox.redelivery_attempt(id, 4000, no_way).unwrap());
    assert_eq!(row(&f)["redeliveries"], 1);
    assert!(file(&f) == saved);
    assert!(f.outbox.redelivery_attempt(id, 6000, None).unwrap());
    f.restart();
    assert_eq!(row(&f)["redeliveries"], 2, "this one was sent");
}

/// D-54: the places are for everybody.
#[test]
fn an_absent_contact_takes_only_some_of_the_places() {
    let (ann, bob) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let mut f = Fixture::new(&[&ann, &bob]);
    let channel: AppChannel = "org.example.app".parse().unwrap();
    let text = "for an app".into();
    let payload = Payload::AppText {
        sent_at_ms: 0,
        channel: channel.clone(),
        text,
    };
    let packet = f.owner.seal(ann.public_key(), payload).unwrap();
    let app = packet.id;
    f.outbox.enqueue_app(packet, channel, HOUR, 1).unwrap();
    let mut ids = Vec::new();
    for n in 0..WAITING_PER_CONTACT {
        f.outbox.check_waiting(ann.id(), 1).unwrap();
        ids.push(f.queue(&ann, &n.to_string()));
    }
    let refused = |f: &Fixture, now| f.outbox.check_waiting(ann.id(), now).is_err();
    assert!(refused(&f, 1));
    f.outbox.check_waiting(bob.id(), 1).unwrap();
    // One that was sent still waits for its receipt. A receipt, or the person, makes room.
    f.deliver(app, &ann);
    assert!(refused(&f, 1), "an app's message is not the person's");
    f.outbox.attempt(ids[0], 1, None).unwrap();
    assert!(f.outbox.begin_transmission(ids[0], 1).unwrap());
    assert!(refused(&f, 1));
    let receipt = Uuid::new_v4();
    assert!(f.outbox.confirm(ids[0], ann.id(), receipt).unwrap());
    f.outbox.check_waiting(ann.id(), 1).unwrap();
    f.queue(&ann, "one more");
    assert!(refused(&f, 1));
    f.outbox.cancel(ids[1]).unwrap();
    f.outbox.check_waiting(ann.id(), 1).unwrap();
    f.queue(&ann, "another one");
    assert!(refused(&f, 1));
    f.outbox.ready(2 * HOUR).unwrap();
    f.outbox.check_waiting(ann.id(), 2 * HOUR).unwrap();
}

#[test]
fn a_crash_between_the_two_saves_neither_loses_nor_repeats_a_message() {
    let ann = Identity::generate().unwrap();
    let mut f = Fixture::new(&[&ann]);
    for n in 0..FINISHED_MOVE_AT {
        let id = f.queue(&ann, &n.to_string());
        f.deliver(id, &ann);
    }
    let all = f.texts(&ann);
    assert_eq!(all.len(), FINISHED_MOVE_AT);
    let before = fs::read(&f.outbox.path).unwrap();
    f.make_room(1);
    assert!(f.file(&ann).exists());
    assert_eq!(f.texts(&ann), all);
    fs::write(&f.outbox.path, before).unwrap();
    f.restart();
    assert_eq!(f.texts(&ann), all);
    assert!(!f.file(&ann).exists(), "the outbox still has them");
    f.make_room(1);
    f.restart();
    assert_eq!(f.texts(&ann), all);
}

#[test]
fn a_deleted_message_or_conversation_leaves_no_text_behind() {
    let (ann, bob) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let mut f = Fixture::new(&[&ann, &bob]);
    let mut ids = Vec::new();
    for n in 0..20 {
        let id = f.queue(&ann, &n.to_string());
        f.deliver(id, &ann);
        ids.push(id);
    }
    let id = f.queue(&bob, "to bob");
    f.deliver(id, &bob);
    f.queue(&ann, "still waiting");
    f.outbox.forget(ids[0]).unwrap();
    assert!(f.outbox.forget(ids[0]).is_err(), "it is gone");
    let history = fs::read_to_string(f.file(&ann)).unwrap();
    assert!(!history.contains(&ids[0].to_string()));
    assert_eq!(f.texts(&ann).len(), 20);
    let rows = f.outbox.personal_index().unwrap();
    let ids: HashSet<_> = rows.map(|row| row.id).collect();
    assert_eq!(f.outbox.forget_texts(ann.id(), &ids).unwrap(), 20);
    for _ in 0..2 {
        assert!(f.texts(&ann).is_empty());
        assert_eq!(f.texts(&bob).len(), 1);
        assert!(!f.file(&ann).exists());
        f.restart();
    }
    let outbox = fs::read_to_string(&f.outbox.path).unwrap();
    assert!(!outbox.contains(&ann.id().to_string()));
}

/// The message arrived, but its receipt comes when its lifetime is over and it is in the history.
#[test]
fn a_late_receipt_still_counts_for_an_older_message() {
    let (ann, bob) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let mut f = Fixture::new(&[&ann, &bob]);
    let mut ids = Vec::new();
    for n in 0..FINISHED_MOVE_AT {
        let id = f.queue(&ann, &n.to_string());
        f.outbox.attempt(id, 1, None).unwrap();
        assert!(f.outbox.begin_transmission(id, 1).unwrap());
        f.outbox.unconfirmed(id, Failure::ReceiptTimeout).unwrap();
        ids.push(id);
    }
    f.make_room(2 * HOUR);
    assert!(
        f.outbox
            .document
            .entries
            .iter()
            .all(|e| e.packet.id != ids[0])
    );
    let state = |f: &Fixture, n: usize| f.texts(&ann)[n].1;
    assert_eq!(state(&f, 0), DeliveryState::Unconfirmed);
    let receipt = Uuid::new_v4();
    assert!(!f.outbox.confirm(ids[0], bob.id(), receipt).unwrap());
    assert!(f.outbox.confirm(ids[0], ann.id(), receipt).unwrap());
    assert!(
        !f.outbox.confirm(ids[0], ann.id(), receipt).unwrap(),
        "once"
    );
    f.restart();
    assert_eq!(state(&f, 0), DeliveryState::Delivered);
    assert_eq!(state(&f, 1), DeliveryState::Unconfirmed);
}
