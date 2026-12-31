//! E-71: the texts to one contact leave in the order in which they were written.
use super::*;
use std::fs;

const HOUR: u64 = 60 * 60 * 1000;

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
        let root = std::env::temp_dir().join(format!("pw-outbox-order-{}", Uuid::new_v4()));
        storage::private_directory(&root).unwrap();
        let owner = Identity::generate().unwrap();
        let outbox = Outbox::open(root.join("outbox.json"), owner.id(), 1000).unwrap();
        Self {
            root,
            owner,
            peer: Identity::generate().unwrap(),
            outbox,
        }
    }

    /// A text to `to` with the envelope id `id`, saved at `now`.
    fn text_to(&mut self, to: PublicKey, id: u128, now: u64) -> Uuid {
        let id = Uuid::from_u128(id);
        let text = Payload::Text {
            sent_at_ms: 0,
            reply: None,
            text: "in order".into(),
        };
        let packet = self.owner.seal_with_id(to, text, id).unwrap();
        self.outbox.enqueue(packet, HOUR, now).unwrap();
        id
    }

    fn text(&mut self, id: u128, now: u64) -> Uuid {
        self.text_to(self.peer.public_key(), id, now)
    }

    /// A text that may wait up to 7 days (`MAX_WAIT_MS`), as one the person writes in a chat.
    fn long_text(&mut self, id: u128, now: u64) -> Uuid {
        let id = Uuid::from_u128(id);
        let text = Payload::Text {
            sent_at_ms: 0,
            reply: None,
            text: "waits long".into(),
        };
        let packet = self
            .owner
            .seal_with_id(self.peer.public_key(), text, id)
            .unwrap();
        self.outbox.enqueue(packet, MAX_WAIT_MS, now).unwrap();
        id
    }

    fn app_text(&mut self, now: u64) -> Uuid {
        let packet = self
            .owner
            .seal(
                self.peer.public_key(),
                Payload::AppText {
                    sent_at_ms: 0,
                    channel: "org.example.chat".parse().unwrap(),
                    text: "an app".into(),
                },
            )
            .unwrap();
        let id = packet.id;
        let channel = "org.example.chat".parse().unwrap();
        self.outbox.enqueue_app(packet, channel, HOUR, now).unwrap();
        id
    }

    /// What the worker takes next at `now`, if anything.
    fn next(&mut self, now: u64) -> Option<Uuid> {
        self.outbox.ready(now).unwrap().map(|entry| entry.packet.id)
    }

    /// The worker hands `id` to a link.
    fn send(&mut self, id: Uuid, now: u64) {
        self.outbox.attempt(id, now, None).unwrap();
        assert!(self.outbox.begin_transmission(id, now).unwrap());
    }

    /// The worker sends everything that is due at `now`, one at a time, and says in which order.
    fn send_all(&mut self, now: u64) -> Vec<Uuid> {
        let mut sent = Vec::new();
        while let Some(id) = self.next(now) {
            self.send(id, now);
            sent.push(id);
        }
        sent
    }

    fn entry(&self, id: Uuid) -> &Entry {
        let mut entries = self.outbox.document.entries.iter();
        entries.find(|entry| entry.packet.id == id).unwrap()
    }

    /// Leave `entry` at the contact's mailbox, as `State::try_drop_off` does.
    fn drop_off(&mut self, entry: &Entry, now: u64) {
        let relay = crate::MailboxRelay {
            address: Some("127.0.0.1:4501".parse().unwrap()),
            public_key: Identity::generate().unwrap().public_key(),
        };
        let deposit =
            Deposit::new(relay, Uuid::new_v4(), self.peer.public_key(), &entry.packet).unwrap();
        let id = entry.packet.id;
        assert!(self.outbox.attach_deposit(id, deposit, now).unwrap());
    }

    /// One pass of the outbox worker at `now` while the contact cannot be reached, as in
    /// `State::process_outbox`: a text that cannot be delivered directly and is due goes to the
    /// mailbox when `mailbox` is set (the newer ones behind it too, and then the pass ends), and
    /// every other try finds no path. A deposit is accepted at once and its receipt query finds
    /// no path. Returns what went to the mailbox, or `None` when nothing was due.
    fn failing_pass(&mut self, now: u64, mailbox: bool) -> Option<Vec<Uuid>> {
        let entry = self.outbox.ready(now).unwrap()?;
        let id = entry.packet.id;
        if entry.state == DeliveryState::Unconfirmed {
            let failure = Some(Failure::NoRoute);
            assert!(self.outbox.query_attempt(id, now, failure).unwrap());
            return Some(Vec::new());
        }
        if entry.mailbox.is_some() {
            assert!(self.outbox.begin_mailbox_attempt(id, now).unwrap());
            let stored = Some(DepositResult::Stored);
            self.outbox.finish_mailbox_attempt(id, stored).unwrap();
            return Some(Vec::new());
        }
        if mailbox && self.outbox.drop_off_due(id, now) {
            self.drop_off(&entry, now);
            return Some(vec![id]);
        }
        let mut dropped = Vec::new();
        if mailbox {
            for newer in self.outbox.given_up_behind(id, now) {
                self.drop_off(&newer, now);
                dropped.push(newer.packet.id);
            }
        }
        if !dropped.is_empty() {
            // E-73: the pass ends there, as the worker's does.
            return Some(dropped);
        }
        self.outbox
            .attempt(id, now, Some(Failure::NoRoute))
            .unwrap();
        Some(dropped)
    }

    /// The worker from `from` until `until` (simulated clock): after each pass it sleeps as long
    /// as `wait_ms` says (nothing wakes it earlier). Returns what went to the mailbox and when.
    fn run_failing(&mut self, from: u64, until: u64, mailbox: bool) -> Vec<(Uuid, u64)> {
        let mut now = from;
        let mut dropped = Vec::new();
        while now < until {
            if let Some(ids) = self.failing_pass(now, mailbox) {
                dropped.extend(ids.into_iter().map(|id| (id, now)));
            }
            let wait = self.outbox.wait_ms(now).unwrap_or(HOUR);
            now = (now + wait).min(until);
        }
        dropped
    }
}

/// When each of the texts written at `written` (offsets in ms from `T0`) would go to the mailbox
/// if it were alone: its own tries every 1, 2, 4, 8, 16 s, the sixth try counts it as given up,
/// and the drop-off comes when it is next due (61 s after it was written).
fn alone(written: u64) -> u64 {
    let mut f = Fixture::new();
    let id = f.text(1, T0 + written);
    let dropped = f.run_failing(T0 + written, T0 + 10 * 60_000, true);
    assert_eq!(dropped[0].0, id);
    dropped[0].1 - T0
}

const T0: u64 = 1_000_000;

/// E-95: at a relay the person's own messages go before the delivery check's test messages.
#[test]
fn own_texts_go_to_the_relays_before_test_messages() {
    let mut f = Fixture::new();
    let channel: AppChannel = crate::node::check::check_channel();
    let test = f
        .owner
        .seal(
            f.peer.public_key(),
            Payload::AppText {
                sent_at_ms: 0,
                channel: channel.clone(),
                text: "test".into(),
            },
        )
        .unwrap();
    let test_id = test.id;
    f.outbox.enqueue_app(test, channel, HOUR, 1000).unwrap();
    let first = f.text(1, 1001);
    let second = f.text(2, 1002);
    let mut rows: Vec<Entry> = f.outbox.internet_rows().cloned().collect();
    Outbox::own_first(&mut rows);
    let order: Vec<Uuid> = rows.iter().map(|row| row.packet.id).collect();
    assert_eq!(order, [first, second, test_id]);

    // A text written after a pass started holds back the tests it has left, nothing else.
    let seen: std::collections::HashSet<Uuid> = [test_id, first].into();
    let test_row = &rows[2];
    assert!(Outbox::test_waits(test_row, &rows, &seen));
    assert!(!Outbox::test_waits(&rows[0], &rows, &seen));
    let all: std::collections::HashSet<Uuid> = order.iter().copied().collect();
    assert!(!Outbox::test_waits(test_row, &rows, &all));
}

/// The cause of the flaky E-56 test: texts saved in the same millisecond were taken in the order
/// of their random envelope ids. Here the ids run against the order of writing.
#[test]
fn texts_written_in_the_same_millisecond_leave_in_the_order_they_were_written() {
    let mut f = Fixture::new();
    let written = [f.text(3, 1000), f.text(2, 1000), f.text(1, 1000)];
    // Stamped 1000, 1001, 1002 (never backwards, item 1): all due by 1002.
    assert_eq!(f.send_all(1002), written);

    // The same after a pause that a found path ends (E-56): all three are due at the same moment.
    let mut f = Fixture::new();
    let written = [f.text(3, 1000), f.text(2, 1000), f.text(1, 1000)];
    for id in written {
        f.outbox.attempt(id, 1000, Some(Failure::NoRoute)).unwrap();
        f.outbox.set_next_attempt_ms(id, 1000 + HOUR);
    }
    assert_eq!(f.next(2000), None);
    assert_eq!(f.outbox.contact_reached(f.peer.id(), 2000).unwrap(), 3);
    assert_eq!(f.send_all(2000), written);
}

/// E-115: a route to a contact set by hand to a different hop wakes what waits for them at
/// once: a waiting text becomes due, and a text still in flight on the old route becomes
/// unconfirmed and due, so its receipt is asked for on the new route before any redelivery.
/// Another contact's text is untouched.
#[test]
fn a_changed_route_wakes_waiting_and_in_flight_texts_at_once() {
    let mut f = Fixture::new();
    let waiting = f.text(1, 1000);
    f.outbox
        .attempt(waiting, 1000, Some(Failure::NoRoute))
        .unwrap();
    f.outbox.set_next_attempt_ms(waiting, 1000 + HOUR);
    let other_key = Identity::generate().unwrap().public_key();
    let other = f.text_to(other_key, 2, 1000);
    f.outbox.set_next_attempt_ms(other, 1000 + HOUR);
    assert_eq!(f.next(2000), None);
    assert_eq!(
        f.outbox.contact_route_changed(f.peer.id(), 2000).unwrap(),
        1
    );
    assert_eq!(f.entry(waiting).next_attempt_ms, 2000);
    assert_eq!(f.entry(other).next_attempt_ms, 1000 + HOUR, "untouched");
    assert_eq!(f.next(2000), Some(waiting));

    let mut f = Fixture::new();
    let sent = f.text(1, 1000);
    f.send(sent, 1000);
    assert_eq!(f.entry(sent).state, DeliveryState::InFlight);
    assert_eq!(
        f.outbox.contact_route_changed(f.peer.id(), 2000).unwrap(),
        1
    );
    let entry = f.entry(sent);
    assert_eq!(entry.state, DeliveryState::Unconfirmed);
    assert_eq!(entry.next_attempt_ms, 2000);
    assert_eq!(f.next(2000), Some(sent), "due for its receipt query now");
    assert_eq!(
        f.outbox.contact_route_changed(f.peer.id(), 3000).unwrap(),
        0
    );
}

/// A text whose try found no path stays first: the next one does not overtake it when the path is
/// there a moment later. Each try counts for the texts behind it that were due, as before, so the
/// worker does not try again at once and the pauses stay as they were.
#[test]
fn a_text_does_not_overtake_an_older_one_whose_try_failed() {
    let mut f = Fixture::new();
    let first = f.text(1, 1000);
    let second = f.text(2, 1001);
    let third = f.text(3, 1002);
    assert_eq!(f.next(1002), Some(first));
    f.outbox
        .attempt(first, 1002, Some(Failure::NoRoute))
        .unwrap();
    assert_eq!(f.next(1002), None, "the others were due and wait with it");
    for id in [first, second, third] {
        let entry = f.entry(id);
        assert_eq!((entry.attempts, entry.next_attempt_ms), (1, 2002));
        assert!(matches!(entry.last_error, Some(Failure::NoRoute)));
    }
    assert_eq!(f.outbox.wait_ms(1002), Some(1000));
    assert_eq!(f.send_all(2002), [first, second, third]);
}

/// A text that is due takes the older ones along: a new text does not wait out the pause of an
/// older one, and it does not leave before it either. Such a try does not count for the older
/// one, which keeps its own tries and pause (E-71 review).
#[test]
fn a_new_text_takes_the_older_waiting_ones_along() {
    let mut f = Fixture::new();
    let first = f.text(1, 1000);
    for at in [1000, 2000, 4000, 8000, 16_000] {
        f.outbox.attempt(first, at, Some(Failure::NoRoute)).unwrap();
    }
    assert_eq!(f.entry(first).next_attempt_ms, 32_000);
    let second = f.text(2, 20_000);
    assert_eq!(f.outbox.wait_ms(20_000), Some(50));
    assert_eq!(f.next(20_000), Some(first));
    // Again no path: the new text waits for its next try, the old one keeps its own.
    f.outbox
        .attempt(first, 20_000, Some(Failure::NoRoute))
        .unwrap();
    assert_eq!(f.next(20_000), None);
    let old = f.entry(first);
    assert_eq!(
        (old.attempts, old.next_attempt_ms, old.last_attempt_ms),
        (5, 32_000, Some(20_000))
    );
    assert_eq!(f.entry(second).next_attempt_ms, 21_000);
    // The new text's own pause ends first, and it takes the older one along.
    assert_eq!(f.next(21_000), Some(first));
    assert_eq!(f.send_all(21_000), [first, second]);
    assert_eq!(f.entry(first).attempts, 5, "sent, and still five tries");
}

/// A connection that failed after the try was counted (`note_failure`) holds the others too.
#[test]
fn a_failed_connection_holds_the_texts_behind_it() {
    let mut f = Fixture::new();
    let first = f.text(1, 1000);
    let second = f.text(2, 1000);
    // Stamped 1000 and 1001 (never backwards, item 1): both due by 1001.
    assert_eq!(f.next(1001), Some(first));
    f.outbox.attempt(first, 1001, None).unwrap();
    f.outbox
        .note_failure(first, Failure::ConnectFailed)
        .unwrap();
    assert_eq!(f.next(1001), None);
    let entry = f.entry(second);
    assert_eq!((entry.attempts, entry.next_attempt_ms), (1, 2001));
    assert!(matches!(entry.last_error, Some(Failure::ConnectFailed)));
    assert_eq!(f.send_all(2001), [first, second]);
}

/// A text whose write failed may not have arrived. The texts written after it wait until it has
/// been sent again (or confirmed), so they do not arrive before it. The worker does not spin
/// meanwhile.
#[test]
fn texts_wait_for_an_older_one_that_is_sent_again() {
    let mut f = Fixture::new();
    let lost = f.text(1, 1000);
    f.send(lost, 1000);
    f.outbox.unconfirmed(lost, Failure::WriteFailed).unwrap();
    let later = f.text(2, 1100);
    assert_eq!(f.next(1100), None, "the lost one is due at 2000");
    assert_eq!(f.outbox.wait_ms(1100), Some(900));
    assert_eq!(f.next(2000), Some(lost));
    assert!(f.outbox.query_attempt(lost, 2000, None).unwrap());
    assert_eq!(f.next(2000), None, "a receipt query carries no text");
    assert_eq!(f.next(3000), Some(lost));
    assert!(f.outbox.redelivery_attempt(lost, 3000, None).unwrap());
    assert_eq!(f.next(3000), Some(later));

    // A receipt ends the wait as well.
    let mut f = Fixture::new();
    let lost = f.text(1, 1000);
    f.send(lost, 1000);
    f.outbox.unconfirmed(lost, Failure::WriteFailed).unwrap();
    let later = f.text(2, 1100);
    assert_eq!(f.next(1100), None);
    let receipt = Uuid::new_v4();
    assert!(
        f.outbox
            .confirm_at(lost, f.peer.id(), receipt, 1200)
            .unwrap()
    );
    assert_eq!(f.next(1200), Some(later));
}

/// A text in flight holds nothing: normal sending does not wait for receipts.
#[test]
fn texts_in_flight_do_not_hold_the_next_ones() {
    let mut f = Fixture::new();
    let first = f.text(1, 1000);
    f.send(first, 1000);
    let second = f.text(2, 1001);
    assert_eq!(f.next(1001), Some(second));
}

/// The order is kept per contact and per app channel. Other contacts, an app's texts and texts that
/// go to a mailbox are neither held nor holding.
#[test]
fn the_order_is_kept_per_contact_and_channel() {
    let mut f = Fixture::new();
    let other = Identity::generate().unwrap();
    let first = f.text(1, 1000);
    f.outbox
        .attempt(first, 1000, Some(Failure::NoRoute))
        .unwrap();
    let to_other = f.text_to(other.public_key(), 2, 1000);
    let app = f.app_text(1000);
    let relay = crate::MailboxRelay {
        address: Some("127.0.0.1:4501".parse().unwrap()),
        public_key: Identity::generate().unwrap().public_key(),
    };
    let packet = f
        .owner
        .seal(
            f.peer.public_key(),
            Payload::Text {
                sent_at_ms: 0,
                reply: None,
                text: "by mailbox".into(),
            },
        )
        .unwrap();
    let dropped = packet.id;
    let deposit = Deposit::new(relay, Uuid::new_v4(), f.peer.public_key(), &packet).unwrap();
    f.outbox
        .enqueue_mailbox(packet, MAX_WAIT_MS, 1000, deposit)
        .unwrap();
    let mut due = f.send_all(1000);
    due.sort();
    let mut expected = vec![to_other, app, dropped];
    expected.sort();
    assert_eq!(due, expected);
    assert_eq!(f.next(2000), Some(first));
}

/// The order of writing is the order of the saved file, so it survives a restart.
#[test]
fn the_order_survives_a_restart() {
    let mut f = Fixture::new();
    let written = [f.text(3, 1000), f.text(2, 1000), f.text(1, 1000)];
    let mut reopened = Outbox::open(f.outbox.path.clone(), f.owner.id(), 2000).unwrap();
    let mut sent = Vec::new();
    while let Some(entry) = reopened.ready(2000).unwrap() {
        let id = entry.packet.id;
        reopened.attempt(id, 2000, None).unwrap();
        assert!(reopened.begin_transmission(id, 2000).unwrap());
        sent.push(id);
    }
    assert_eq!(sent, written);
}

/// E-71 review (medium): the newer texts take the oldest one along, but its tries there do not
/// count. So each text reaches the six tries and goes to the contact's mailbox when it would
/// alone, about a minute after it was written. Before, the oldest got a try for every due time of
/// every newer text and went to the mailbox far too early (after 17 s with a second text 2 s
/// later, after 9 s with three within 6 s), and then arrived after the newer ones that went
/// directly once the contact was back.
#[test]
fn every_text_goes_to_the_mailbox_when_it_would_alone() {
    for written in [
        vec![0, 2000],
        vec![0, 3000, 6000],
        vec![0, 1000, 2000, 3000, 4000],
        vec![0, 500, 20_000, 45_000],
    ] {
        let mut f = Fixture::new();
        let mut ids = Vec::new();
        let mut dropped = Vec::new();
        let mut now = T0;
        for (index, at) in written.iter().enumerate() {
            dropped.extend(f.run_failing(now, T0 + at, true));
            now = T0 + at;
            ids.push(f.text(index as u128 + 1, now));
        }
        dropped.extend(f.run_failing(now, T0 + 10 * 60_000, true));
        let times: Vec<_> = ids
            .iter()
            .map(|id| {
                let found = dropped.iter().find(|(dropped, _)| dropped == id);
                found.map(|(_, at)| at - T0)
            })
            .collect();
        let expected: Vec<_> = written.iter().map(|at| Some(alone(*at))).collect();
        assert_eq!(times, expected, "written at {written:?}");
        assert_eq!(expected[0], Some(61_000));
    }
}

/// E-71 review (low): a newer text that cannot be delivered directly goes to the mailbox at its
/// own time also when the first text cannot go there. Here the first one was left at the mailbox
/// once, and its mailbox changed before the copy was taken, so it is back on the direct path and
/// is never left at a mailbox again (D-18).
#[test]
fn a_newer_text_goes_to_the_mailbox_when_the_first_one_cannot() {
    let mut f = Fixture::new();
    let first = f.text(1, T0);
    for at in [0, 1000, 3000, 7000, 15_000, 31_000] {
        f.outbox
            .attempt(first, T0 + at, Some(Failure::NoRoute))
            .unwrap();
    }
    let entry = f.entry(first).clone();
    f.drop_off(&entry, T0 + 61_000);
    f.outbox
        .abandon_changed_deposit(first, T0 + 61_000)
        .unwrap();
    assert!(f.entry(first).mailbox.is_none());
    let second = f.text(2, T0 + 61_000);
    let dropped = f.run_failing(T0 + 61_000, T0 + 10 * 60_000, true);
    assert_eq!(dropped, [(second, T0 + alone(61_000))]);
    assert!(f.entry(first).mailbox.is_none(), "never a second time");
    // The first one is still tried at its own times, and still first.
    assert!(f.entry(first).attempts > 6);
    assert_eq!(f.next(T0 + HOUR - 1), Some(first));
}

/// E-71 review (high): sixteen texts that wait for an absent contact for three days. The oldest is
/// taken along at every due time of every newer one, but it counts only its own tries: about one
/// in 30 s, like each of the others. Before, it counted them all, passed the 100,000 tries a saved
/// outbox may hold after about 56 hours, and from then on every try failed to be noted, so the
/// worker took it again every 50 ms and sent nothing to anyone until it expired.
#[test]
fn many_texts_waiting_for_days_keep_their_own_tries() {
    const DAY: u64 = 24 * HOUR;
    let mut f = Fixture::new();
    // Sixteen moments within the first two hours, the same in every run.
    let mut seed: u64 = 71;
    let mut written: Vec<u64> = (0..16)
        .map(|_| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % (2 * HOUR)
        })
        .collect();
    written.sort_unstable();
    let mut ids = Vec::new();
    let (mut now, until) = (T0, T0 + 3 * DAY);
    let (mut in_a_row, mut most_in_a_row) = (0, 0);
    let mut next_text = written.iter().peekable();
    while now < until {
        while next_text.peek().is_some_and(|at| T0 + **at <= now) {
            next_text.next();
            ids.push((f.long_text(ids.len() as u128 + 1, now), now));
        }
        f.failing_pass(now, false);
        // Nothing waits before the first text.
        let wait = f.outbox.wait_ms(now).unwrap_or(until - now);
        in_a_row = if wait == 50 { in_a_row + 1 } else { 0 };
        most_in_a_row = most_in_a_row.max(in_a_row);
        let next_write = next_text.peek().map_or(until, |at| T0 + **at);
        now = (now + wait).min(next_write).min(until).max(now + 1);
    }
    assert_eq!(ids.len(), 16);
    for (id, at) in ids {
        let attempts = u64::from(f.entry(id).attempts);
        // Its own tries: 1, 2, 4, 8 and 16 s apart, then every 30 s.
        let own = (until - at) / 30_000 + 6;
        assert!(
            attempts <= own,
            "{attempts} tries, at most {own} of its own"
        );
        assert!(
            attempts + own / 20 >= own,
            "{attempts} tries, about {own} of its own"
        );
    }
    // Several texts can be due within 50 ms of each other, but the worker never goes on taking
    // one text every 50 ms.
    assert!(
        most_in_a_row <= 3,
        "the worker waited only 50 ms {most_in_a_row} times in a row"
    );
}

/// When a text written at `written` would go to the mailbox if it were alone and its contact's
/// mailbox became known only at `known` (offsets in ms from `T0`).
fn alone_known_at(written: u64, known: u64) -> u64 {
    let mut f = Fixture::new();
    let id = f.text(1, T0 + written);
    assert!(f.run_failing(T0 + written, T0 + known, false).is_empty());
    let dropped = f.run_failing(T0 + known, T0 + 15 * 60_000, true);
    assert_eq!(dropped[0].0, id);
    dropped[0].1 - T0
}

/// E-73 (re-check of E-71 round 2, low): the contact's mailbox becomes known only after every text
/// gave up, so a newer text can be due to go there before the oldest one. The pass that leaves it
/// at the mailbox ends there, and the oldest one is not tried on its account: every text still
/// goes when it would alone. Before, the oldest one's try in that pass was counted, and its
/// drop-off came up to a pause (30 s) later.
#[test]
fn texts_go_to_a_mailbox_known_late_when_they_would_alone() {
    let mut newer_first = false;
    for (written, known) in [
        (vec![0, 20_000], 160_000),
        (vec![0, 20_000], 175_000),
        (vec![0, 3000, 6000], 200_000),
        (vec![0, 500, 20_000, 45_000], 150_000),
        (vec![0, 10_000, 25_000, 40_000, 55_000], 240_000),
    ] {
        let mut f = Fixture::new();
        let mut ids = Vec::new();
        let mut now = T0;
        for (index, at) in written.iter().enumerate() {
            assert!(f.run_failing(now, T0 + at, false).is_empty());
            now = T0 + at;
            ids.push(f.text(index as u128 + 1, now));
        }
        assert!(f.run_failing(now, T0 + known, false).is_empty());
        let dropped = f.run_failing(T0 + known, T0 + 15 * 60_000, true);
        for (index, (id, at)) in ids.iter().zip(&written).enumerate() {
            let went = dropped.iter().find(|(dropped, _)| dropped == id);
            let went = went.map(|(_, went)| went - T0);
            let alone = alone_known_at(*at, known);
            // Texts due at the same moment go one pass after another, and the worker waits at
            // least 50 ms between passes (`wait_ms`). A try counted on another text's account
            // would cost a pause of 30 s.
            assert!(
                went.is_some_and(|went| (alone..=alone + 1000).contains(&went)),
                "text {index} went at {went:?}, alone at {alone}: written at {written:?}, \
                 mailbox known at {known}"
            );
        }
        newer_first |= dropped.first().is_some_and(|(id, _)| *id != ids[0]);
    }
    assert!(
        newer_first,
        "in some case a newer text goes to the mailbox first"
    );
}

/// A test that was missing (re-check of E-71 round 2, filed with E-73). It covers E-71's code,
/// not E-73's early end of the pass, so it passes without E-73 too: the first text is taken
/// along by a newer one while its own pause is not over, and the connection fails. The first
/// one keeps its own count and time; the newer one was due, so it counts the try with the same
/// error; nothing is tried again at once; and at its own time the first one's try counts again.
#[test]
fn a_taken_along_try_that_cannot_connect_keeps_the_first_ones_count() {
    let mut f = Fixture::new();
    let first = f.text(1, T0);
    for at in [0, 1000, 3000] {
        f.outbox
            .attempt(first, T0 + at, Some(Failure::NoRoute))
            .unwrap();
    }
    let own = (f.entry(first).attempts, f.entry(first).next_attempt_ms);
    assert_eq!(own, (3, T0 + 7000));
    let second = f.text(2, T0 + 4000);
    assert_eq!(
        f.next(T0 + 4000),
        Some(first),
        "the new text takes the first one along"
    );
    f.outbox.attempt(first, T0 + 4000, None).unwrap();
    f.outbox
        .note_failure(first, Failure::ConnectFailed)
        .unwrap();
    let entry = f.entry(first);
    assert_eq!((entry.attempts, entry.next_attempt_ms), own);
    assert_eq!(entry.last_attempt_ms, Some(T0 + 4000));
    assert!(matches!(entry.last_error, Some(Failure::ConnectFailed)));
    let entry = f.entry(second);
    assert_eq!((entry.attempts, entry.next_attempt_ms), (1, T0 + 5000));
    assert!(matches!(entry.last_error, Some(Failure::ConnectFailed)));
    assert_eq!(f.next(T0 + 4000), None, "nothing is tried again at once");
    assert_eq!(f.outbox.wait_ms(T0 + 4000), Some(1000));
    assert_eq!(f.next(T0 + 7000), Some(first));
    f.outbox
        .attempt(first, T0 + 7000, Some(Failure::NoRoute))
        .unwrap();
    assert_eq!(f.entry(first).attempts, 4);
}

/// Second review N2: parts written by `enqueue_parts` carry no new field. The file an older
/// (0.3.22) build reads has exactly the old document and entry keys, and the parts sit one
/// millisecond apart so their order needs no saved counter.
#[test]
fn enqueue_parts_writes_no_new_fields_and_times_parts_apart() {
    let mut fixture = Fixture::new();
    let items = (0..3)
        .map(|index| {
            let packet = fixture
                .owner
                .seal_with_id(
                    fixture.peer.public_key(),
                    Payload::Text {
                        sent_at_ms: 0,
                        text: "part".into(),
                        reply: None,
                    },
                    Uuid::from_u128(900 + index),
                )
                .unwrap();
            (packet, None)
        })
        .collect();
    fixture
        .outbox
        .enqueue_parts(&fixture.owner, items, HOUR, 5_000, vec![None, None, None])
        .unwrap();
    let raw = fs::read_to_string(fixture.root.join("outbox.json")).unwrap();
    assert!(!raw.contains("\"seq\""), "no seq field in the outbox file");
    assert!(
        !raw.contains("next_seq"),
        "no next_seq field in the outbox file"
    );
    let document: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let keys: Vec<&str> = document
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        ["entries", "owner", "version"],
        "the 0.3.22 document keys"
    );
    const ENTRY_KEYS: [&str; 28] = [
        "packet",
        "state",
        "created_at_ms",
        "expires_at_ms",
        "attempts",
        "last_attempt_ms",
        "next_attempt_ms",
        "last_error",
        "receipt_id",
        "receipt_queries",
        "last_query_error",
        "redeliveries",
        "last_redelivery_error",
        "mailbox",
        "inner",
        "kind",
        "query",
        "message_id",
        "channel",
        "finished_at_ms",
        "drop_off_ms",
        "group_scope",
        "removal_notice",
        "removal_answer",
        "scoped_rounds",
        "control_resend_started_ms",
        "left",
        "confirmed_ms",
    ];
    let entries = document["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    for entry in entries {
        for key in entry.as_object().unwrap().keys() {
            assert!(
                ENTRY_KEYS.contains(&key.as_str()),
                "unknown entry key {key}"
            );
        }
    }
    let times: Vec<u64> = entries
        .iter()
        .map(|entry| entry["created_at_ms"].as_u64().unwrap())
        .collect();
    assert_eq!(times, [5_000, 5_001, 5_002]);
}

/// Third review item 1: two texts written a few milliseconds apart (or with the clock
/// stepped back) are stamped in written order, so the sender's screen never mixes them.
/// A stamp far ahead of the clock is ignored rather than pushing new times away.
#[test]
fn a_text_written_moments_later_is_stamped_after_the_previous_one() {
    let mut f = Fixture::new();
    let first = f.text(11, 5_000);
    let second = f.text(12, 5_002);
    let third = f.text(13, 5_001);
    assert_eq!(f.entry(first).created_at_ms, 5_000);
    assert_eq!(f.entry(second).created_at_ms, 5_002);
    assert_eq!(
        f.entry(third).created_at_ms,
        5_003,
        "the clock stepped back; still after"
    );
    let order: Vec<Uuid> = f
        .outbox
        .personal_index()
        .unwrap()
        .filter(|row| row.id == second)
        .map(|row| row.id)
        .collect();
    assert_eq!(order, [second]);
    // A stamp far ahead of the clock (it once ran an hour fast) does not push the next
    // text's time (or expiry) away: once the clock is back, new texts stamp at `now`.
    let far = f.text(14, 3_605_000);
    assert_eq!(f.entry(far).created_at_ms, 3_605_000);
    let after = f.text(15, 5_004);
    assert_eq!(f.entry(after).created_at_ms, 5_004);
}
