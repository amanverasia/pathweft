//! E-49: older own messages leave the inbox for the history and stay retained messages.
use super::*;
use std::{fs, os::unix::fs::PermissionsExt};

struct Fixture {
    root: PathBuf,
    owner: Identity,
    inbox: Inbox,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("pw-inbox-history-{}", Uuid::new_v4()));
        let owner = Identity::generate().unwrap();
        let inbox = Self::open(&root, &owner);
        Self { root, owner, inbox }
    }

    fn open(root: &Path, owner: &Identity) -> Inbox {
        let mut inbox = Inbox::open(root.join("inbox.json"), owner).unwrap();
        inbox.keep_history(root.join("history"), owner).unwrap();
        inbox
    }

    fn restart(&mut self) {
        self.inbox = Self::open(&self.root, &self.owner);
    }

    fn file(&self, contact: &Identity) -> PathBuf {
        self.root
            .join("history")
            .join(format!("{}.json", contact.id()))
    }

    fn packet(&self, from: &Identity, text: &str) -> Envelope {
        let text = text.to_owned();
        from.seal(
            self.owner.public_key(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text,
            },
        )
        .unwrap()
    }

    fn accept(&mut self, from: &Identity, packet: &Envelope) -> Result<Acceptance> {
        self.inbox.accept(&self.owner, from.public_key(), packet, 1)
    }

    /// A `Secure` text: the packet's own content does not matter, the label names the ciphertext.
    fn secure(&mut self, from: &Identity, id: Uuid, text: &str, n: u32) -> Result<Acceptance> {
        let packet = self.packet(from, "transport");
        let text = text.to_owned();
        self.inbox.accept_inner_as(
            &self.owner,
            from.public_key(),
            &packet,
            id,
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text,
            },
            1,
            Some(label(n)),
        )
    }

    /// Fill the inbox with newer messages from somebody else, so that everything before moves.
    fn push_out(&mut self) {
        let other = Identity::generate().unwrap();
        for _ in 0..OWN_MOVE_AT + 1 {
            let packet = self.packet(&other, "newer");
            self.accept(&other, &packet).unwrap();
        }
    }

    fn ids(&self, contact: &Identity) -> HashSet<Uuid> {
        let rows = self.inbox.personal_index().unwrap();
        rows.filter(|(source, ..)| *source == contact.id())
            .map(|(_, id, _)| id)
            .collect()
    }

    fn texts(&self, contact: &Identity) -> Vec<String> {
        let rows: Vec<_> = self.inbox.personal_index().unwrap().collect();
        rows.into_iter()
            .filter(|(source, ..)| *source == contact.id())
            .map(|(source, id, _)| {
                let scope = Scope::Owner(None);
                let row = self.inbox.read(id, Some(source), &self.owner, scope);
                row.unwrap()["text"].as_str().unwrap().to_owned()
            })
            .collect()
    }
}

fn label(n: u32) -> Label {
    Label {
        ratchet_pub: [7; 32],
        n,
    }
}

#[test]
fn own_messages_never_fill_the_inbox_and_all_stay_readable() {
    let mut f = Fixture::new();
    let (ann, bob) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let names = |who: &str| (0..120).map(|n| format!("{who} {n}")).collect::<Vec<_>>();
    for n in 0..120 {
        for (who, name) in [(&ann, "ann"), (&bob, "bob")] {
            let packet = f.packet(who, &format!("{name} {n}"));
            let new = f.accept(who, &packet).unwrap();
            assert!(matches!(new, Acceptance::New { .. }));
            // Half of the places stay free for apps and for a burst of new messages.
            assert!(f.inbox.document.messages.len() <= CAPACITY / 2);
        }
    }
    for _ in 0..2 {
        assert_eq!(f.texts(&ann), names("ann"));
        assert_eq!(f.texts(&bob), names("bob"));
        f.restart();
    }
    assert!(f.inbox.summary()["older"].as_u64().unwrap() >= 240 - OWN_MOVE_AT as u64);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&f.root.join("history")), 0o700);
    assert_eq!(mode(&f.file(&ann)), 0o600);
    assert!(!fs::read_to_string(f.file(&ann)).unwrap().contains("ann "));
    // The inbox file keeps its version: an older program can still read it.
    let inbox: Value = serde_json::from_slice(&fs::read(&f.inbox.path).unwrap()).unwrap();
    assert_eq!(inbox["version"], u64::from(VERSION));
}

#[test]
fn a_repeat_of_an_older_message_is_a_duplicate_and_its_receipt_can_be_asked_for() {
    let mut f = Fixture::new();
    let ann = Identity::generate().unwrap();
    let plain = f.packet(&ann, "plain");
    f.accept(&ann, &plain).unwrap();
    let id = Uuid::new_v4();
    f.secure(&ann, id, "secure", 1).unwrap();
    f.push_out();
    assert_eq!(f.texts(&ann), ["plain", "secure"]);
    for m in &f.inbox.document.messages {
        assert_ne!(m.packet.source, ann.id(), "both have moved");
    }
    let repeat = f.accept(&ann, &plain).unwrap();
    assert!(matches!(repeat, Acceptance::Duplicate));
    // The same message under another ciphertext: its label is remembered from now on.
    assert!(!f.inbox.has_label(ann.id(), &label(2)).unwrap());
    let repeat = f.secure(&ann, id, "secure", 2).unwrap();
    assert!(matches!(repeat, Acceptance::Duplicate));
    f.restart();
    for n in [1, 2] {
        assert!(f.inbox.has_label(ann.id(), &label(n)).unwrap());
        let named = f.inbox.message_for_label(ann.id(), &label(n)).unwrap();
        assert_eq!(named, Some(id));
    }
    let labels = f.inbox.labels_for(ann.id(), id).unwrap();
    assert_eq!(labels, [label(1), label(2)]);
    assert_eq!(f.texts(&ann).len(), 2, "a repeat is not shown again");

    let slot = |f: &Fixture, id| f.inbox.receipt_slot(ann.id(), id).unwrap();
    assert!(f.inbox.retained_from(plain.id, ann.id()).unwrap());
    assert!(!f.inbox.retained_from(plain.id, f.owner.id()).unwrap());
    assert!(matches!(slot(&f, plain.id), ReceiptSlot::Plain));
    assert!(matches!(slot(&f, id), ReceiptSlot::Unminted));
    let receipt = |f: &Fixture| {
        let payload = Payload::Receipt { message_id: id };
        f.owner.seal(ann.public_key(), payload).unwrap()
    };
    let (first, second) = (receipt(&f), receipt(&f));
    let stored = f.inbox.store_receipt(ann.id(), id, first.clone());
    assert!(stored.unwrap());
    let stored = f.inbox.store_receipt(ann.id(), id, second.clone());
    assert!(!stored.unwrap(), "the first one stays");
    f.restart();
    let ReceiptSlot::Stored(held) = slot(&f, id) else {
        panic!("the receipt was not kept");
    };
    assert_eq!(held.id, first.id);
    let replaced = f.inbox.replace_receipt(ann.id(), id, second.clone());
    assert!(replaced.unwrap());
    assert!(matches!(slot(&f, id), ReceiptSlot::Stored(held) if held.id == second.id));
    let plain_receipt = f.inbox.replace_receipt(ann.id(), plain.id, receipt(&f));
    assert!(
        plain_receipt.is_err(),
        "a plain message has no stored receipt"
    );
}

#[test]
fn another_message_with_an_older_id_is_refused() {
    let mut f = Fixture::new();
    let ann = Identity::generate().unwrap();
    let plain = f.packet(&ann, "plain");
    f.accept(&ann, &plain).unwrap();
    f.push_out();
    let mut forged = f.packet(&ann, "something else");
    forged.id = plain.id;
    // An envelope binds its id, so a contact can only build this with a sealed inner payload.
    let text = "something else".to_owned();
    let refused = f.inbox.accept_inner_as(
        &f.owner,
        ann.public_key(),
        &forged,
        plain.id,
        Payload::Text {
            sent_at_ms: 0,
            reply: None,
            text,
        },
        1,
        Some(label(1)),
    );
    let refused = refused.err().unwrap().to_string();
    assert_eq!(refused, "conflicting authenticated message id");
    assert_eq!(f.texts(&ann), ["plain"]);
}

#[test]
fn deleting_an_older_message_removes_its_text_and_keeps_it_away() {
    let mut f = Fixture::new();
    let (ann, bob) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let id = Uuid::new_v4();
    f.secure(&ann, id, "from ann", 1).unwrap();
    f.push_out();
    // Two senders may use one id: the caller must say whose message it means.
    f.secure(&bob, id, "from bob", 1).unwrap();
    let scope = Scope::Owner(None);
    assert!(f.inbox.forget(id, None, scope).is_err());
    assert!(f.inbox.read(id, None, &f.owner, scope).is_err());
    f.inbox.forget(id, Some(ann.id()), scope).unwrap();
    assert!(!f.file(&ann).exists(), "no text is left");
    f.restart();
    assert_eq!(f.texts(&bob), ["from bob"]);
    let repeat = f.secure(&ann, id, "from ann", 1).unwrap();
    assert!(matches!(repeat, Acceptance::Forgotten));
    assert!(f.texts(&ann).is_empty());
}

#[test]
fn deleting_a_contacts_messages_spares_apps_and_others() {
    let mut f = Fixture::new();
    let (ann, bob) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let old = f.packet(&ann, "old");
    f.accept(&ann, &old).unwrap();
    f.push_out();
    let channel: AppChannel = "org.example.app".parse().unwrap();
    let app = Payload::AppText {
        sent_at_ms: 0,
        channel: channel.clone(),
        text: "for an app".into(),
    };
    let app = ann.seal(f.owner.public_key(), app).unwrap();
    f.accept(&ann, &app).unwrap();
    for (who, text) in [(&ann, "new"), (&bob, "bob")] {
        let packet = f.packet(who, text);
        f.accept(who, &packet).unwrap();
    }
    assert_eq!(f.texts(&ann), ["old", "new"]);
    let ids = f.ids(&ann);
    let others = f.ids(&bob);
    assert_eq!(f.inbox.forget_texts(ann.id(), &others).unwrap(), 0);
    assert_eq!(f.inbox.forget_texts(ann.id(), &ids).unwrap(), 2);
    assert_eq!(f.inbox.forget_texts(ann.id(), &ids).unwrap(), 0);
    for _ in 0..2 {
        assert!(f.texts(&ann).is_empty());
        assert_eq!(f.texts(&bob), ["bob"]);
        assert_eq!(f.inbox.entries(Scope::Owner(Some(&channel))).len(), 1);
        f.restart();
    }
    let repeat = f.accept(&ann, &old).unwrap();
    assert!(matches!(repeat, Acceptance::Forgotten));
}

#[test]
fn a_crash_between_the_two_saves_neither_loses_nor_repeats_a_message() {
    // Between the saves of a move: the history has the rows, the inbox has not let go of them.
    let mut f = Fixture::new();
    let ann = Identity::generate().unwrap();
    for n in 0..OWN_MOVE_AT {
        let packet = f.packet(&ann, &n.to_string());
        f.accept(&ann, &packet).unwrap();
    }
    let before = fs::read(&f.inbox.path).unwrap();
    let packet = f.packet(&ann, "moves the older half");
    f.accept(&ann, &packet).unwrap();
    assert!(f.file(&ann).exists());
    fs::write(&f.inbox.path, before).unwrap();
    f.restart();
    let all: Vec<_> = (0..OWN_MOVE_AT).map(|n| n.to_string()).collect();
    assert_eq!(f.texts(&ann), all);

    // Between the saves of a deletion: the inbox has the marker, the history still the text.
    let (_, id, _) = f.inbox.personal_index().unwrap().next().unwrap();
    let before = fs::read(f.file(&ann)).unwrap();
    f.inbox.forget(id, None, Scope::Owner(None)).unwrap();
    fs::write(f.file(&ann), before).unwrap();
    f.restart();
    assert_eq!(f.texts(&ann), all[1..]);
    let history = fs::read_to_string(f.file(&ann)).unwrap();
    assert!(!history.contains(&id.to_string()));
}

#[test]
fn a_history_that_cannot_be_saved_refuses_only_when_the_inbox_is_full() {
    let mut f = Fixture::new();
    let ann = Identity::generate().unwrap();
    storage::fail_after_rename::arm(&f.file(&ann));
    for n in 0..CAPACITY {
        let packet = f.packet(&ann, &n.to_string());
        f.accept(&ann, &packet).unwrap();
    }
    let packet = f.packet(&ann, "one more");
    let refused = f.accept(&ann, &packet).err().unwrap().to_string();
    assert!(refused.contains("injected failure"), "{refused}");
    let mut all: Vec<_> = (0..CAPACITY).map(|n| n.to_string()).collect();
    assert_eq!(f.texts(&ann), all, "nothing is listed twice");
    storage::fail_after_rename::disarm(&f.file(&ann));
    f.accept(&ann, &packet).unwrap();
    all.push("one more".into());
    assert_eq!(f.texts(&ann), all);
    f.restart();
    assert_eq!(f.texts(&ann), all);
}

#[test]
fn a_contact_whose_history_cannot_be_saved_does_not_make_others_appear_twice() {
    let mut f = Fixture::new();
    let mut people = [Identity::generate().unwrap(), Identity::generate().unwrap()];
    people.sort_by_key(Identity::id);
    let [ann, bob] = people; // Files are written in this order: Ann's is saved, Bob's is not.
    storage::fail_after_rename::arm(&f.file(&bob));
    let all: Vec<_> = (0..CAPACITY / 2).map(|n| n.to_string()).collect();
    for text in &all {
        for who in [&ann, &bob] {
            let packet = f.packet(who, text);
            f.accept(who, &packet).unwrap();
        }
    }
    assert!(f.file(&ann).exists());
    for _ in 0..2 {
        assert_eq!(f.texts(&ann), all);
        assert_eq!(f.texts(&bob), all);
        storage::fail_after_rename::disarm(&f.file(&bob));
        f.restart();
    }
}

#[test]
fn a_deletion_that_failed_halfway_can_be_tried_again() {
    let mut f = Fixture::new();
    let ann = Identity::generate().unwrap();
    for text in ["one", "two"] {
        let packet = f.packet(&ann, text);
        f.accept(&ann, &packet).unwrap();
    }
    f.push_out();
    let mut rows = f.inbox.personal_index().unwrap();
    let (_, id, _) = rows.find(|(source, ..)| *source == ann.id()).unwrap();
    drop(rows);
    let scope = Scope::Owner(None);
    storage::fail_after_rename::arm(&f.file(&ann));
    assert!(f.inbox.forget(id, None, scope).is_err());
    assert_eq!(f.texts(&ann), ["one", "two"], "it said that it failed");
    storage::fail_after_rename::disarm(&f.file(&ann));
    f.inbox.forget(id, None, scope).unwrap();
    assert_eq!(f.texts(&ann), ["two"]);
    let ids = f.ids(&ann);
    assert_eq!(f.inbox.forget_texts(ann.id(), &ids).unwrap(), 1);
    f.restart();
    assert!(f.texts(&ann).is_empty());
}

#[test]
fn own_messages_make_room_when_apps_hold_their_places() {
    let mut f = Fixture::new();
    let ann = Identity::generate().unwrap();
    for app in 0..APP_PLACES / APP_SHARE_MESSAGES {
        for _ in 0..APP_SHARE_MESSAGES {
            let channel = format!("org.example.app{app}").parse().unwrap();
            let text = "for an app".into();
            let payload = Payload::AppText {
                sent_at_ms: 0,
                channel,
                text,
            };
            let packet = ann.seal(f.owner.public_key(), payload).unwrap();
            f.accept(&ann, &packet).unwrap();
        }
    }
    let all: Vec<_> = (0..100).map(|n| n.to_string()).collect();
    for text in &all {
        let packet = f.packet(&ann, text);
        f.accept(&ann, &packet).unwrap();
    }
    assert_eq!(f.texts(&ann), all);
    let apps = f.inbox.summary()["app_messages"].as_u64();
    assert_eq!(apps, Some(APP_PLACES as u64), "no app message was moved");
}

#[test]
fn a_message_that_no_longer_fits_stays_away_also_after_a_crash() {
    let mut f = Fixture::new();
    let ann = Identity::generate().unwrap();
    let first = f.packet(&ann, "0");
    f.accept(&ann, &first).unwrap();
    let mut n = 1;
    while f.inbox.older(ann.id()).len() < crate::history::KEEP {
        let packet = f.packet(&ann, &n.to_string());
        f.accept(&ann, &packet).unwrap();
        n += 1;
    }
    // The next move drops the oldest messages. The node stops right after the history was saved.
    storage::fail_after_rename::arm(&f.file(&ann));
    for _ in 0..OWN_MOVE_AT / 2 {
        let packet = f.packet(&ann, &n.to_string());
        f.accept(&ann, &packet).unwrap();
        n += 1;
    }
    storage::fail_after_rename::disarm(&f.file(&ann));
    let saved = fs::read_to_string(f.file(&ann)).unwrap();
    assert!(
        !saved.contains(&first.id.to_string()),
        "the file was not saved"
    );
    f.restart();
    let repeat = f.accept(&ann, &first).unwrap();
    assert!(matches!(repeat, Acceptance::Forgotten));
    let kept = f.texts(&ann);
    let newest: Vec<_> = (n - kept.len()..n).map(|n| n.to_string()).collect();
    assert_eq!(kept, newest);
}

#[test]
fn only_the_newest_messages_of_a_contact_are_kept_and_a_dropped_one_stays_away() {
    let mut f = Fixture::new();
    let ann = Identity::generate().unwrap();
    let first = f.packet(&ann, "0");
    f.accept(&ann, &first).unwrap();
    let count = crate::history::KEEP + 3 * OWN_MOVE_AT;
    for n in 1..count {
        let packet = f.packet(&ann, &n.to_string());
        f.accept(&ann, &packet).unwrap();
    }
    let kept = f.texts(&ann);
    assert!(kept.len() >= crate::history::KEEP && kept.len() < count);
    let newest: Vec<_> = (count - kept.len()..count).map(|n| n.to_string()).collect();
    assert_eq!(kept, newest);
    let repeat = f.accept(&ann, &first).unwrap();
    assert!(matches!(repeat, Acceptance::Forgotten));
}
