//! D-56: when one of the person's own texts first left this device, over what, and when it was
//! confirmed. Optional fields, written only when known, with no new file version (D-50).
use super::*;
use crate::mailbox::MailboxRelay;
use pathweft_core::discovery::LinkKind;
use std::fs;

const HOUR: u64 = 60 * 60 * 1000;
/// A clock that is set (after `CLOCK_SET_MS`).
const NOW: u64 = 1_800_000_000_000;

struct Fixture {
    root: PathBuf,
    owner: Identity,
    peer: Identity,
    outbox: Outbox,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("pw-outbox-journey-{}", Uuid::new_v4()));
        storage::private_directory(&root).unwrap();
        let (owner, peer) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let outbox = Self::open(&root, &owner);
        Self {
            root,
            owner,
            peer,
            outbox,
        }
    }

    fn open(root: &Path, owner: &Identity) -> Outbox {
        let mut outbox = Outbox::open(root.join("outbox.json"), owner.id(), NOW).unwrap();
        outbox.keep_history(root.join("history")).unwrap();
        outbox
    }

    fn restart(&mut self) {
        self.outbox = Self::open(&self.root, &self.owner);
    }

    fn packet(&self) -> Envelope {
        let text = "a text of the person".to_owned();
        self.owner
            .seal(
                self.peer.public_key(),
                Payload::Text {
                    sent_at_ms: 0,
                    reply: None,
                    text,
                },
            )
            .unwrap()
    }

    fn queue(&mut self) -> Uuid {
        let packet = self.packet();
        let id = packet.id;
        self.outbox.enqueue(packet, HOUR, NOW).unwrap();
        id
    }

    /// Send `id` over `left` and confirm it at `confirmed`.
    fn deliver(&mut self, id: Uuid, left: Option<Left>, at: u64, confirmed: u64) {
        self.outbox.attempt(id, at, None).unwrap();
        assert!(self.outbox.begin_transmission_over(id, at, left).unwrap());
        let (peer, receipt) = (self.peer.id(), Uuid::new_v4());
        assert!(
            self.outbox
                .confirm_at(id, peer, receipt, confirmed)
                .unwrap()
        );
    }

    fn own(&self, id: Uuid) -> OwnText {
        let mut rows = self.outbox.personal_index().unwrap();
        rows.find(|row| row.id == id).unwrap()
    }

    fn raw(&self) -> Value {
        serde_json::from_slice(&fs::read(self.root.join("outbox.json")).unwrap()).unwrap()
    }

    fn raw_entry(&self, id: Uuid) -> Value {
        let raw = self.raw();
        let entries = raw["entries"].as_array().unwrap();
        let entry = entries.iter().find(|e| e["packet"]["id"] == json!(id));
        entry.unwrap().clone()
    }
}

#[test]
fn a_text_keeps_when_and_over_what_it_left_and_when_it_was_confirmed() {
    let mut f = Fixture::new();
    let older = f.queue();
    let id = f.queue();
    let left = Left::found(NOW + 5, LinkKind::Ble, Some((2, 3)));
    f.deliver(id, Some(left), NOW + 5, NOW + 9);
    for _ in 0..2 {
        let row = f.own(id);
        assert_eq!((row.left, row.confirmed_ms), (Some(left), Some(NOW + 9)));
        let waiting = f.own(older);
        assert_eq!((waiting.left, waiting.confirmed_ms), (None, None));
        // Only the entry that has them writes them, and the file keeps its version.
        assert_eq!(f.raw()["version"], storage::version::OUTBOX);
        let saved = f.raw_entry(id);
        assert_eq!(
            saved["left"],
            json!({"at_ms": NOW + 5, "over": "bluetooth", "hops": [2, 3]})
        );
        assert_eq!(saved["confirmed_ms"], NOW + 9);
        let untouched = f.raw_entry(older);
        assert!(untouched.get("left").is_none() && untouched.get("confirmed_ms").is_none());
        // Never in the owner's listing, which has little room left in its frame.
        for entry in f.outbox.list()["entries"].as_array().unwrap() {
            assert!(entry.get("left").is_none() && entry.get("confirmed_ms").is_none());
        }
        f.restart();
    }
}

#[test]
fn only_the_first_way_out_counts_and_only_for_the_persons_own_text() {
    let mut f = Fixture::new();
    let id = f.queue();
    let first = Left::fixed(NOW + 1);
    f.outbox.attempt(id, NOW + 1, None).unwrap();
    assert!(
        f.outbox
            .begin_transmission_over(id, NOW + 1, Some(first))
            .unwrap()
    );
    f.outbox.unconfirmed(id, Failure::WriteFailed).unwrap();
    // A later try over another way does not change when and how it first left.
    let mut entry = f.outbox.document.entries[0].clone();
    entry.leaves(Some(Left::found(NOW + 7, LinkKind::Lan, Some((1, 1)))));
    assert_eq!(entry.left, Some(first));
    assert_eq!(
        f.raw_entry(id)["left"],
        json!({"at_ms": NOW + 1, "over": "fixed"})
    );
    // An app's text and the node's own entries keep nothing of it.
    let channel: AppChannel = "test.app".parse().unwrap();
    let packet = f.packet();
    let app = packet.id;
    f.outbox.enqueue_app(packet, channel, HOUR, NOW).unwrap();
    f.outbox.attempt(app, NOW + 2, None).unwrap();
    let way = Some(Left::fixed(NOW + 2));
    assert!(f.outbox.begin_transmission_over(app, NOW + 2, way).unwrap());
    let (peer, receipt) = (f.peer.id(), Uuid::new_v4());
    assert!(f.outbox.confirm_at(app, peer, receipt, NOW + 3).unwrap());
    let saved = f.raw_entry(app);
    assert!(saved.get("left").is_none() && saved.get("confirmed_ms").is_none());
}

#[test]
fn a_mailbox_that_takes_the_copy_is_how_the_text_left() {
    let mut f = Fixture::new();
    let packet = f.packet();
    let id = packet.id;
    let relay = MailboxRelay {
        address: Some("127.0.0.1:4501".parse().unwrap()),
        public_key: Identity::generate().unwrap().public_key(),
    };
    let deposit = Deposit::new(relay, Uuid::new_v4(), f.peer.public_key(), &packet).unwrap();
    f.outbox
        .enqueue_mailbox(packet, MAX_WAIT_MS, NOW, deposit)
        .unwrap();
    // A full mailbox took nothing.
    assert!(f.outbox.begin_mailbox_attempt(id, NOW + 1).unwrap());
    let full = Some(DepositResult::Full);
    f.outbox.finish_mailbox_attempt(id, full).unwrap();
    assert_eq!(f.own(id).left, None);
    assert!(f.outbox.begin_mailbox_attempt(id, NOW + 2).unwrap());
    let stored = Some(DepositResult::Stored);
    f.outbox.finish_mailbox_attempt(id, stored).unwrap();
    let left = Left {
        at_ms: NOW + 2,
        over: Over::Mailbox,
        hops: None,
    };
    assert_eq!(f.own(id).left, Some(left));
    f.restart();
    assert_eq!(f.own(id).left, Some(left));
    assert_eq!(
        f.raw_entry(id)["left"],
        json!({"at_ms": NOW + 2, "over": "mailbox"})
    );
}

#[test]
fn the_history_keeps_both_and_a_late_receipt_there_says_when() {
    let mut f = Fixture::new();
    let first = f.queue();
    let left = Left::found(NOW + 1, LinkKind::Other, Some((1, 2)));
    f.outbox.attempt(first, NOW + 1, None).unwrap();
    assert!(
        f.outbox
            .begin_transmission_over(first, NOW + 1, Some(left))
            .unwrap()
    );
    f.outbox
        .unconfirmed(first, Failure::ReceiptTimeout)
        .unwrap();
    let mut delivered = Vec::new();
    for n in 0..FINISHED_MOVE_AT as u64 {
        let id = f.queue();
        f.deliver(
            id,
            Some(Left::fixed(NOW + 10 + n)),
            NOW + 10 + n,
            NOW + 20 + n,
        );
        delivered.push(id);
    }
    // The first one ended without a receipt: it and the older delivered ones move on.
    let contacts = HashMap::from([(f.peer.id(), f.peer.public_key())]);
    f.outbox
        .move_finished(&f.owner, &contacts, first_expiry(&f, first))
        .unwrap();
    let in_history = |f: &Fixture, id: Uuid| {
        !f.outbox
            .document
            .entries
            .iter()
            .any(|e| e.message_id() == id)
    };
    assert!(in_history(&f, first) && in_history(&f, delivered[0]));
    let moved = f.own(delivered[0]);
    assert_eq!(
        (moved.left, moved.confirmed_ms),
        (Some(Left::fixed(NOW + 10)), Some(NOW + 20))
    );
    // A receipt that comes after the message went to the history says when it came.
    let before = now_ms().unwrap();
    let (peer, receipt) = (f.peer.id(), Uuid::new_v4());
    assert!(f.outbox.confirm_at(first, peer, receipt, NOW + 99).unwrap());
    for _ in 0..2 {
        let late = f.own(first);
        assert_eq!(late.state, DeliveryState::Delivered);
        assert_eq!(late.left, Some(left));
        assert!(late.confirmed_ms.is_some_and(|at| at >= before));
        f.restart();
    }
    let history =
        fs::read_to_string(f.root.join("history").join(format!("{}.json", f.peer.id()))).unwrap();
    assert!(history.contains("\"confirmed_ms\"") && history.contains("\"over\":\"other\""));
}

/// The time at which `id` counts as done although it is unconfirmed: its lifetime ended.
fn first_expiry(f: &Fixture, id: Uuid) -> u64 {
    let entries = f.outbox.document.entries.iter();
    let entry = entries.clone().find(|e| e.message_id() == id).unwrap();
    entry.lifetime().0
}

#[test]
fn a_file_with_such_a_field_in_the_wrong_place_is_refused() {
    let mut f = Fixture::new();
    let id = f.queue();
    f.deliver(id, Some(Left::fixed(NOW + 1)), NOW + 1, NOW + 2);
    let path = f.root.join("outbox.json");
    let good = fs::read_to_string(&path).unwrap();
    let mut cases = Vec::new();
    // A confirmation time on a message that was not delivered.
    let mut raw = f.raw();
    raw["entries"][0]["state"] = json!("unconfirmed");
    raw["entries"][0]["receipt_id"] = Value::Null;
    cases.push(raw);
    // Hops for a route that was set by hand.
    let mut raw = f.raw();
    raw["entries"][0]["left"]["hops"] = json!([1, 1]);
    cases.push(raw);
    // A path whose fewest links are more than its most.
    let mut raw = f.raw();
    raw["entries"][0]["left"] = json!({"at_ms": 1, "over": "lan", "hops": [3, 2]});
    cases.push(raw);
    // A way out that nobody knows.
    let mut raw = f.raw();
    raw["entries"][0]["left"]["over"] = json!("pigeon");
    cases.push(raw);
    for case in cases {
        storage::write_private_state(
            &path,
            f.owner.id(),
            &serde_json::to_vec(&case).unwrap(),
            MAX_FILE_BYTES,
        )
        .unwrap();
        assert!(
            Outbox::open(path.clone(), f.owner.id(), NOW).is_err(),
            "{case}"
        );
    }
    storage::write_private_state(&path, f.owner.id(), good.as_bytes(), MAX_FILE_BYTES).unwrap();
    f.restart();
    assert_eq!(f.own(id).confirmed_ms, Some(NOW + 2));
}

/// A text whose first send is a resend (its first copy went out without a known way, for example a
/// mailbox copy that never got through) gets its `left` from that resend, and keeps it.
#[test]
fn a_text_that_first_leaves_by_a_resend_says_how() {
    let mut f = Fixture::new();
    let id = f.queue();
    f.outbox.attempt(id, NOW, None).unwrap();
    assert!(f.outbox.begin_transmission_over(id, NOW, None).unwrap());
    f.outbox.unconfirmed(id, Failure::ConnectFailed).unwrap();
    assert_eq!(f.own(id).left, None);
    let first = Left::fixed(NOW + 10_000);
    assert!(
        f.outbox
            .redelivery_attempt_over(id, NOW + 10_000, None, Some(first))
            .unwrap()
    );
    assert_eq!(f.own(id).left, Some(first));
    let later = Left::fixed(NOW + 20_000);
    f.outbox
        .redelivery_attempt_over(id, NOW + 20_000, None, Some(later))
        .unwrap();
    f.restart();
    assert_eq!(f.own(id).left, Some(first), "kept, also across a restart");
}

/// A text that was sent but got no receipt in its lifetime stays `unconfirmed`, and nothing sends it
/// again: the chat must not say "on its way" for ever. Before the end of its lifetime it has not
/// given up; a text that never left becomes `expired` instead, and a confirmed one never gives up.
#[test]
fn a_sent_text_without_a_receipt_gives_up_at_the_end_of_its_lifetime() {
    let mut f = Fixture::new();
    let id = f.queue();
    f.outbox.attempt(id, NOW, None).unwrap();
    assert!(f.outbox.begin_transmission_over(id, NOW, None).unwrap());
    f.outbox.unconfirmed(id, Failure::ReceiptTimeout).unwrap();
    let own = f.own(id);
    let end = own.expires_at_ms.unwrap();
    assert!(!own.gave_up(NOW + 1));
    assert!(!own.gave_up(end - 1));
    assert!(own.gave_up(end));
    let mut history_row = own;
    history_row.expires_at_ms = None;
    assert!(
        history_row.gave_up(NOW),
        "an unconfirmed history row ended its lifetime"
    );
    let mut delivered = f.own(id);
    delivered.state = DeliveryState::Delivered;
    assert!(!delivered.gave_up(end));
    let queued = f.queue();
    assert!(!f.own(queued).gave_up(end + 1), "only a sent text gives up");
}
