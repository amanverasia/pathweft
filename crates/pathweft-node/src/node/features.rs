//! Knowing what the other phone can do (0.3.23 step R2; design section 4).
//!
//! Two phones learn this from each other as soon as their session speaks, and ask again with
//! growing pauses until they know ([`ASK_PAUSES_MS`], then once a day): nearby with the
//! capability probe (version 3, the answer kept through `peer_features.rs`; design section 4),
//! and with no nearby route with a small `Features` message over the established session,
//! never through the outbox or a mailbox, and never as a first flight. A phone of 0.3.24 or
//! older answers the probe with 2 and drops `Features`, so it gets a few frames a day.
//!
//! Receiving `Features` only ever raises the saved version. A phone that receives one answers
//! with its own `Features` unless it sent that contact one in the last 12 hours, so an answer
//! is not answered again. The one exception: a `Features` that raises the sender to 3 here is
//! always answered, because the sender may just have been updated and everything this phone
//! sent it before was dropped. A version rises once, so this cannot go back and forth.
//!
//! The one gate, [`State::peer_takes_new_forms`], decides whether the new forms (a reply link,
//! a reaction) may be sealed for a contact at all: the saved version must be 3 or higher and
//! the proof of that version must be fresh (within a day). The freshness rule is the downgrade
//! guard: a contact that went back to an older app stops proving version 3 (no probe answer, no
//! `Features`, no reply, no reaction), so after the window replies go out as ordinary texts. A
//! fresh challenge-bound probe answer that negotiates lower lowers the saved version at once
//! (see `receive_capability` in `groupmsg.rs`).

use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

/// Version 3 means replies and reactions.
pub(super) const FEATURES_VERSION: u8 = 3;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// A received `Features` is answered unless one was sent to the contact inside this time.
const ANSWER_QUIET_MS: u64 = 12 * 60 * 60 * 1000;
/// How long a proof of version 3 stays fresh for the gate.
const PROOF_FRESH_MS: u64 = DAY_MS;
/// Frames sent in one pass, as with internet offers.
const SENDS_PER_TICK: usize = 4;
/// The pauses after the first, second and third question; later ones are a day apart. The
/// first is longer than the probe's own spacing, so it is never swallowed by it.
const ASK_PAUSES_MS: [u64; 3] = [15_000, 60_000, 10 * 60 * 1000];
/// A contact that comes back nearby starts the pauses over, but not more often than this.
const ROUND_FLOOR_MS: u64 = 12 * 60 * 60 * 1000;
/// A probe from a contact we know as older that asks for 3 starts the pauses over, but not
/// more often than this.
const HINT_FLOOR_MS: u64 = 10 * 60 * 1000;
/// After an attempt that sent nothing (no speaking session, or the link refused it) the next
/// one waits this long, doubled each time up to [`RETRY_MAX_MS`].
const RETRY_FIRST_MS: u64 = 3_000;
const RETRY_MAX_MS: u64 = 60_000;
/// How often the node looks for a question or an answer that is due.
pub(super) const FEATURES_TICK: std::time::Duration = std::time::Duration::from_secs(3);
const MAX_ROWS: usize = 512;
const FILE_VERSION: u8 = 1;
const MAX_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThrottleRow {
    /// Last `Features` sent to this contact.
    #[serde(default)]
    sent_ms: u64,
    /// Last answering `Features` sent to this contact.
    #[serde(default)]
    answer_ms: u64,
    /// Last time this contact proved its version (probe answer, `Features`, reply, reaction).
    #[serde(default)]
    proof_ms: u64,
    /// Questions asked (probe or `Features`) since this contact was last proven.
    #[serde(default)]
    asks: u8,
    /// When the last question went out.
    #[serde(default)]
    ask_ms: u64,
    /// When the first question of these went out.
    #[serde(default)]
    round_ms: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u8,
    owner: NodeId,
    rows: std::collections::BTreeMap<NodeId, ThrottleRow>,
}

/// Per-contact `Features` throttle and version-proof times, saved across restarts in one small
/// private file. A missing, damaged, oversized or foreign file starts empty and never stops
/// the node; saves run on a blocking thread only.
pub(crate) struct FeaturesThrottle {
    path: PathBuf,
    owner: NodeId,
    rows: Mutex<std::collections::BTreeMap<NodeId, ThrottleRow>>,
    /// Contacts whose `Features` answer is owed at the next tick, and whether it goes out even
    /// inside the quiet time (memory only).
    answer_pending: Mutex<HashMap<NodeId, bool>>,
    /// Contacts seen without a nearby route (memory only).
    away: Mutex<HashSet<NodeId>>,
    /// When the last attempt that sent nothing was made, and how many failed in a row (memory
    /// only). Not a question: it does not count in `asks`.
    failed: Mutex<HashMap<NodeId, (u64, u32)>>,
    /// When a probe from a contact last started the pauses over (memory only).
    hinted: Mutex<HashMap<NodeId, u64>>,
    save_lock: Mutex<()>,
    scheduled: AtomicU64,
    /// Tests only: how far ahead of the real clock this node's passes run.
    #[cfg(test)]
    pub(crate) skew_ms: AtomicU64,
    /// Tests only: how often a pass read a session.
    #[cfg(test)]
    pub(crate) session_reads: AtomicU64,
    written: Mutex<u64>,
    #[cfg(test)]
    last_save: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl FeaturesThrottle {
    pub(crate) fn open(control: &Path, owner: NodeId) -> Arc<Self> {
        let path = storage::state_path(control, ".features.json")
            .unwrap_or_else(|_| control.with_extension("features.json"));
        let rows = match storage::read_private_json::<Stored>(&path, MAX_BYTES) {
            Ok(Some(stored)) if stored.version == FILE_VERSION && stored.owner == owner => stored
                .rows
                .into_iter()
                .take(MAX_ROWS)
                .collect::<std::collections::BTreeMap<_, _>>(),
            _ => std::collections::BTreeMap::new(),
        };
        Arc::new(Self {
            path,
            owner,
            rows: Mutex::new(rows),
            answer_pending: Mutex::new(HashMap::new()),
            away: Mutex::new(HashSet::new()),
            failed: Mutex::new(HashMap::new()),
            hinted: Mutex::new(HashMap::new()),
            save_lock: Mutex::new(()),
            scheduled: AtomicU64::new(0),
            #[cfg(test)]
            skew_ms: AtomicU64::new(0),
            #[cfg(test)]
            session_reads: AtomicU64::new(0),
            written: Mutex::new(0),
            #[cfg(test)]
            last_save: Mutex::new(None),
        })
    }

    fn row(&self, peer: NodeId) -> ThrottleRow {
        self.rows
            .lock()
            .unwrap()
            .get(&peer)
            .copied()
            .unwrap_or_default()
    }

    fn mark(self: &Arc<Self>, peer: NodeId, change: impl FnOnce(&mut ThrottleRow)) {
        let changed = {
            let mut rows = self.rows.lock().unwrap();
            if !rows.contains_key(&peer) && rows.len() >= MAX_ROWS {
                return;
            }
            let row = rows.entry(peer).or_default();
            let before = *row;
            change(row);
            *row != before
        };
        if changed {
            self.schedule_save();
        }
    }

    /// Tests only: how often and when last this contact was asked.
    #[cfg(test)]
    pub(crate) fn asked(&self, peer: NodeId) -> (u8, u64) {
        let row = self.row(peer);
        (row.asks, row.ask_ms)
    }

    fn proof_ms(&self, peer: NodeId) -> u64 {
        self.row(peer).proof_ms
    }

    fn proof_fresh(&self, peer: NodeId, now_ms: u64) -> bool {
        let proof = self.proof_ms(peer);
        proof > 0 && now_ms.saturating_sub(proof) < PROOF_FRESH_MS
    }

    pub(crate) fn mark_sent(self: &Arc<Self>, peer: NodeId, now_ms: u64) {
        self.mark(peer, |row| row.sent_ms = now_ms);
    }

    pub(crate) fn mark_answer(self: &Arc<Self>, peer: NodeId, now_ms: u64) {
        self.mark(peer, |row| row.answer_ms = now_ms);
    }

    pub(crate) fn mark_proof(self: &Arc<Self>, peer: NodeId, now_ms: u64) {
        // Review L3: the proof time is written to disk at most once an hour. A proof noted
        // inside the hour keeps the in-memory freshness it already had; an explicit clear
        // (0, on a session reset) and a simulated past time always apply.
        let stored = self.proof_ms(peer);
        if now_ms > 0
            && stored > 0
            && now_ms >= stored
            && now_ms.saturating_sub(stored) < 60 * 60 * 1000
        {
            return;
        }
        self.mark(peer, |row| row.proof_ms = now_ms);
    }

    /// The session the proof was gathered on is gone: forget the proof.
    pub(crate) fn forget_session(self: &Arc<Self>, peer: NodeId) {
        self.mark(peer, |row| row.proof_ms = 0);
    }

    /// Whether the next question to a contact that is not proven may go now.
    fn ask_due(&self, peer: NodeId, now_ms: u64) -> bool {
        let row = self.row(peer);
        if row.asks == 0 {
            return true;
        }
        let pause = ASK_PAUSES_MS
            .get(usize::from(row.asks) - 1)
            .copied()
            .unwrap_or(DAY_MS);
        now_ms.saturating_sub(row.ask_ms) >= pause
    }

    pub(crate) fn mark_asked(self: &Arc<Self>, peer: NodeId, now_ms: u64) {
        self.mark(peer, |row| {
            if row.asks == 0 {
                row.round_ms = now_ms;
            }
            row.asks = row.asks.saturating_add(1);
            row.ask_ms = now_ms;
        });
    }

    /// The contact is proven: the next time it is not, the pauses start from the beginning.
    pub(crate) fn mark_answered(self: &Arc<Self>, peer: NodeId) {
        if self.row(peer).asks > 0 {
            self.mark(peer, |row| row.asks = 0);
        }
    }

    /// Whether an attempt may be made: not too soon after one that sent nothing.
    fn retry_due(&self, peer: NodeId, now_ms: u64) -> bool {
        self.failed
            .lock()
            .unwrap()
            .get(&peer)
            .is_none_or(|(at, fails)| {
                let pause = RETRY_FIRST_MS << (fails - 1).min(5);
                now_ms.saturating_sub(*at) >= pause.min(RETRY_MAX_MS)
            })
    }

    fn mark_failed(&self, peer: NodeId, now_ms: u64) {
        let mut failed = self.failed.lock().unwrap();
        let entry = failed.entry(peer).or_default();
        *entry = (now_ms, entry.1.saturating_add(1));
    }

    /// Something arrived from the contact, or a route to it is back: its session may speak now.
    pub(crate) fn heard_from(&self, peer: NodeId) {
        self.failed.lock().unwrap().remove(&peer);
    }

    /// Note whether a contact has a nearby route. One that comes back starts the pauses over,
    /// at most once in [`ROUND_FLOOR_MS`], so a link that flaps costs nothing more.
    fn note_nearby(self: &Arc<Self>, peer: NodeId, nearby: bool, now_ms: u64) {
        let mut away = self.away.lock().unwrap();
        if !nearby {
            away.insert(peer);
            return;
        }
        if !away.remove(&peer) {
            return;
        }
        drop(away);
        // A new route asks at once.
        self.heard_from(peer);
        let row = self.row(peer);
        if row.asks > 0 && now_ms.saturating_sub(row.round_ms) >= ROUND_FLOOR_MS {
            self.mark(peer, |row| row.asks = 0);
        }
    }

    /// A contact known as older just asked for 3: it was updated, or has only now added this
    /// phone, so what was asked before is worth asking again now.
    fn hint_updated(self: &Arc<Self>, peer: NodeId, now_ms: u64) -> bool {
        let mut hinted = self.hinted.lock().unwrap();
        if hinted
            .get(&peer)
            .is_some_and(|at| now_ms.saturating_sub(*at) < HINT_FLOOR_MS)
        {
            return false;
        }
        hinted.insert(peer, now_ms);
        drop(hinted);
        self.mark_answered(peer);
        true
    }

    /// Nothing was sent to this contact for 12 hours, so a received `Features` is answered.
    fn answer_due(&self, peer: NodeId, now_ms: u64) -> bool {
        let row = self.row(peer);
        let last = row.sent_ms.max(row.answer_ms);
        last == 0 || now_ms.saturating_sub(last) >= ANSWER_QUIET_MS
    }

    /// The contact sent `Features`: it asks because ITS proof is stale, whatever ours is.
    /// `raised` says it also raised what we knew of the contact to 3.
    fn received(&self, peer: NodeId, raised: bool, now_ms: u64) {
        if raised || self.answer_due(peer, now_ms) {
            *self.answer_pending.lock().unwrap().entry(peer).or_default() |= raised;
        }
    }

    fn take_answer_pending(&self, peer: NodeId) {
        self.answer_pending.lock().unwrap().remove(&peer);
    }

    /// Review L2: drop every row (and owed answer) for contacts no longer in the contact
    /// list, so a full store cannot keep a new contact out.
    fn retain_contacts(self: &Arc<Self>, keep: impl Fn(NodeId) -> bool) {
        let changed = {
            let mut rows = self.rows.lock().unwrap();
            let before = rows.len();
            rows.retain(|peer, _| keep(*peer));
            rows.len() != before
        };
        self.answer_pending
            .lock()
            .unwrap()
            .retain(|peer, _| keep(*peer));
        self.away.lock().unwrap().retain(|peer| keep(*peer));
        self.failed.lock().unwrap().retain(|peer, _| keep(*peer));
        self.hinted.lock().unwrap().retain(|peer, _| keep(*peer));
        if changed {
            self.schedule_save();
        }
    }

    fn answer_pending_contacts(&self) -> Vec<(NodeId, bool)> {
        self.answer_pending
            .lock()
            .unwrap()
            .iter()
            .map(|(peer, raised)| (*peer, *raised))
            .collect()
    }

    fn save_now(&self) -> Result<()> {
        let stored = {
            let rows = self.rows.lock().unwrap();
            Stored {
                version: FILE_VERSION,
                owner: self.owner,
                rows: rows.clone(),
            }
        };
        let bytes = serde_json::to_vec(&stored)?;
        match storage::write_private_state(&self.path, self.owner, &bytes, MAX_BYTES) {
            Ok(()) => Ok(()),
            Err(_) => {
                let _ = std::fs::remove_file(&self.path);
                storage::write_private_state(&self.path, self.owner, &bytes, MAX_BYTES)
            }
        }
    }

    fn schedule_save(self: &Arc<Self>) {
        let this = Arc::clone(self);
        let generation = self.scheduled.fetch_add(1, Ordering::SeqCst) + 1;
        let task = move || {
            let _guard = this.save_lock.lock().unwrap();
            {
                let mut written = this.written.lock().unwrap();
                if generation < *written {
                    return;
                }
                *written = generation;
            }
            let _ = this.save_now();
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            #[cfg(test)]
            {
                *self.last_save.lock().unwrap() = Some(handle.spawn_blocking(task));
            }
            #[cfg(not(test))]
            {
                handle.spawn_blocking(task);
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn wait_saved(&self) {
        let handle = self.last_save.lock().unwrap().take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }
}

impl State {
    fn features_now(&self) -> u64 {
        let now = outbox::now_ms().unwrap_or(0);
        #[cfg(test)]
        let now = now + self.features.skew_ms.load(Ordering::Relaxed);
        now
    }

    /// This contact just proved its version (probe answer, `Features`, reply or reaction).
    pub(super) fn features_note_proof(&self, peer: NodeId) {
        self.features.mark_proof(peer, self.features_now());
    }

    /// The saved capability version for a pinned contact (`0` when nothing was learned).
    pub(super) fn peer_version(&self, peer: NodeId) -> u8 {
        self.groupmsg.contact_version(peer)
    }

    /// THE gate for the new forms (steps R4 and R5): a reply link or a reaction may be sealed
    /// for this contact only when its saved version is 3 or higher and that proof is fresh.
    /// Callers decide under the contact's session lock, before sealing.
    pub(super) fn peer_takes_new_forms(&self, peer: NodeId) -> bool {
        self.peer_version(peer) >= FEATURES_VERSION
            && self.features.proof_fresh(peer, self.features_now())
    }

    /// Raise a contact's saved version from what it proved. Received values only raise here;
    /// the single exception is a fresh probe answer (see `receive_capability`).
    pub(super) fn features_raise(&self, peer: NodeId, version: u8) {
        let negotiated = version.min(self.groupmsg.announced());
        let before = self.peer_version(peer);
        self.groupmsg.raise_contact_version(peer, negotiated);
        self.features_note_proof(peer);
        // A photo may be waiting to hear this.
        if before < items::ITEM_FEATURE_VERSION && negotiated >= items::ITEM_FEATURE_VERSION {
            self.item_route_found();
        }
    }

    /// Handle a received `Features`: raise (never lower), note the proof, and owe an answer of
    /// our own at the next tick unless one went to this contact in the last 12 hours.
    pub(super) fn features_receive(&self, peer: NodeId, version: u8) {
        let before = self.peer_version(peer);
        self.features_raise(peer, version);
        let raised = before < FEATURES_VERSION && self.peer_version(peer) >= FEATURES_VERSION;
        self.features.received(peer, raised, self.features_now());
        self.features_wake.notify_one();
    }

    /// A contact's probe asked for version 3 or higher (the probe's replay guard has passed).
    pub(super) fn features_probed_by(&self, peer: NodeId, version: u8) {
        if version >= FEATURES_VERSION
            && self.peer_version(peer) < FEATURES_VERSION
            && self.features.hint_updated(peer, self.features_now())
        {
            self.features_wake.notify_one();
        }
    }

    /// What `peer_takes_replies` may say (review M2): "yes" only when a reply link may
    /// actually be sealed now (saved version 3 or higher with a fresh proof); a saved 3 whose
    /// proof went stale is "unknown", like a contact never learned; a known lower version is
    /// "no".
    pub(super) fn peer_takes_replies(&self, peer: NodeId) -> &'static str {
        if self.peer_takes_new_forms(peer) {
            "yes"
        } else if self.peer_version(peer) == 0 || self.peer_version(peer) >= FEATURES_VERSION {
            "unknown"
        } else {
            "no"
        }
    }

    /// Whether this contact's session is established and speaking right now (no step spent).
    async fn session_speaks(&self, contact: NodeId) -> bool {
        let Some(sessions) = &self.sessions else {
            return false;
        };
        #[cfg(test)]
        self.features.session_reads.fetch_add(1, Ordering::Relaxed);
        match sessions.lock(contact).await {
            Ok(guard) => sessions.peer_speaks_locked(&guard).unwrap_or(false),
            Err(_) => false,
        }
    }

    /// Whether something could be sent to this contact now: it is nearby or the internet queue
    /// has an active route and room, and the last attempt was not too recent.
    fn can_ask(&self, contact: NodeId, nearby: bool, now_ms: u64) -> bool {
        (nearby || self.internet_direct_room(contact)) && self.features.retry_due(contact, now_ms)
    }

    /// Whether a text to this contact is still on its way out: it goes before any question.
    fn text_leaving(&self, contact: NodeId) -> bool {
        self.outbox.lock().unwrap().text_leaving(contact)
    }

    /// Seal and send one `Features` directly over the established session: nearby when a route
    /// exists, else through the one-shot internet queue when it has room. Never a first flight,
    /// never the outbox, never a mailbox. False when nothing went out (and no throttle is spent).
    async fn send_features_to(&self, pin: PublicKey, answer: bool, raised: bool) -> bool {
        let contact = pin.node_id();
        if self.is_blocked(&contact) || self.contact(&contact) != Some(pin) {
            return false;
        }
        let now = self.features_now();
        let nearby = self.nearby_route(&contact);
        if answer && !raised && !self.features.answer_due(contact, now) {
            return false;
        }
        let Some(sessions) = &self.sessions else {
            return false;
        };
        if !nearby && !self.internet_direct_room(contact) {
            return false;
        }
        let features = Inner::Features {
            version: self.groupmsg.announced(),
        };
        let plaintext = match features.to_bytes() {
            Ok(p) => p,
            Err(_) => return false,
        };
        let sealed = {
            let guard = match sessions.lock(contact).await {
                Ok(g) => g,
                Err(_) => return false,
            };
            if self.is_blocked(&contact) || !sessions.peer_speaks_locked(&guard).unwrap_or(false) {
                return false;
            }
            match sessions.encrypt_locked(&guard, &plaintext) {
                Ok(s) => s,
                Err(_) => return false,
            }
        };
        self.note_active_send(contact, &sealed);
        let packet = match self
            .identity
            .seal(pin, Payload::secure(&sealed.header, &sealed.ciphertext))
        {
            Ok(p) => p,
            Err(_) => return false,
        };
        self.counters.secure_sent.fetch_add(1, Ordering::Relaxed);
        let sent = if nearby {
            self.endpoint_reply(packet, None).await.is_ok()
        } else {
            self.queue_internet_direct(packet)
        };
        if sent {
            if answer {
                self.features.mark_answer(contact, now);
            } else {
                self.features.mark_sent(contact, now);
            }
        }
        sent
    }

    /// One pass: answer owed `Features`, then ask every contact that is not proven and whose
    /// pause is over. Returns how many frames went out.
    pub(crate) async fn features_tick(&self) -> Result<usize> {
        // The node's own job and a caller never decide on the same contact at once.
        let _pass = self.features_pass.lock().await;
        // Review L2: prune both saved stores together with the contact list, so rows for
        // forgotten contacts cannot fill a store and keep a new contact out.
        {
            let known: HashSet<NodeId> = self.contacts.read().unwrap().keys().copied().collect();
            self.features.retain_contacts(|peer| known.contains(&peer));
            if let Some(features) = self.groupmsg.peer_features() {
                let known = &known;
                features.retain_contacts(|peer| known.contains(&peer));
            }
        }
        let mut sent = 0;
        for (contact, raised) in self.features.answer_pending_contacts() {
            let Some(pin) = self.contact(&contact) else {
                self.features.take_answer_pending(contact);
                continue;
            };
            let now = self.features_now();
            if !self.can_ask(contact, self.nearby_route(&contact), now)
                || self.text_leaving(contact)
            {
                continue;
            }
            if self.send_features_to(pin, true, raised).await {
                sent += 1;
                self.features.heard_from(contact);
                self.features.take_answer_pending(contact);
            } else if !raised && !self.features.answer_due(contact, self.features_now()) {
                // Something went out since the answer was owed: it served as the answer.
                self.features.take_answer_pending(contact);
            } else {
                self.features.mark_failed(contact, now);
            }
        }
        let pins: Vec<PublicKey> = self.contacts.read().unwrap().values().copied().collect();
        for pin in pins {
            if sent >= SENDS_PER_TICK {
                break;
            }
            let contact = pin.node_id();
            if self.is_blocked(&contact) || self.contact(&contact) != Some(pin) {
                continue;
            }
            if self.peer_takes_new_forms(contact) {
                self.features.mark_answered(contact);
                continue;
            }
            let now = self.features_now();
            let nearby = self.nearby_route(&contact);
            self.features.note_nearby(contact, nearby, now);
            // Cheap questions first: this runs every few seconds for every contact, and only a
            // contact that can be asked now is worth a read of its session.
            if !self.features.ask_due(contact, now)
                || !self.can_ask(contact, nearby, now)
                || (!nearby && self.groupmsg.probe_recent(contact))
                || self.text_leaving(contact)
            {
                continue;
            }
            if !self.session_speaks(contact).await {
                self.features.mark_failed(contact, now);
                continue;
            }
            // Nearby the probe asks (and alone can find that the peer went back); with no
            // nearby route `Features` does, unless a probe's answer is still coming.
            let asked = if nearby {
                self.send_capability_reprobe(pin, contact).await
            } else {
                self.send_features_to(pin, false, false).await
            };
            if asked {
                self.features.heard_from(contact);
                self.features.mark_asked(contact, now);
                sent += 1;
            } else {
                self.features.mark_failed(contact, now);
            }
        }
        Ok(sent)
    }
}

impl Node {
    /// One `Features` pass at the current time (see `State::features_tick`).
    pub async fn features_tick(&self) -> Result<usize> {
        self.state.features_tick().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(index: u64) -> NodeId {
        format!("{:064x}", index + 1).parse::<NodeId>().unwrap()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pw-features-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        dir.join("control.sock")
    }

    /// Review L3: the proof time only moves once an hour; the proof and the questions asked
    /// survive a reopen.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn proof_saves_hourly_and_questions_survive_a_restart() {
        let control = scratch("seen");
        let owner = peer(9_999);
        let throttle = FeaturesThrottle::open(&control, owner);
        throttle.mark_asked(peer(1), 1_000);
        throttle.mark_proof(peer(1), 10_000);
        throttle.mark_proof(peer(1), 70_000);
        assert_eq!(
            throttle.row(peer(1)).proof_ms,
            10_000,
            "inside the hour: kept"
        );
        throttle.mark_proof(peer(1), 10_000 + 3_700_000);
        assert_eq!(throttle.row(peer(1)).proof_ms, 3_710_000);
        throttle.wait_saved().await;
        let reopened = FeaturesThrottle::open(&control, owner);
        let row = reopened.row(peer(1));
        assert_eq!((row.asks, row.ask_ms), (1, 1_000));
        assert_eq!(row.proof_ms, 3_710_000);
        let _ = std::fs::remove_dir_all(control.parent().unwrap());
    }

    /// Review L2: a full throttle store refuses new rows until the contact list prunes it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_full_store_prunes_with_the_contact_list() {
        let control = scratch("full");
        let owner = peer(9_998);
        let throttle = FeaturesThrottle::open(&control, owner);
        for index in 0..MAX_ROWS as u64 {
            throttle.mark_sent(peer(index), 1);
        }
        throttle.mark_sent(peer(777_777), 1);
        assert_eq!(
            throttle.row(peer(777_777)).sent_ms,
            0,
            "a full store keeps the new contact out"
        );
        throttle.retain_contacts(|id| id == peer(0));
        throttle.mark_sent(peer(777_777), 1);
        assert_eq!(
            throttle.row(peer(777_777)).sent_ms,
            1,
            "after pruning with the contact list the new contact fits"
        );
        let _ = std::fs::remove_dir_all(control.parent().unwrap());
    }

    const HOUR: u64 = 60 * 60 * 1000;
    const STEP: u64 = HOUR / 6;

    struct Phone {
        store: Arc<FeaturesThrottle>,
        other: NodeId,
        /// How far this phone's clock is from the true time.
        skew: u64,
        sends_replies: bool,
        /// True times at which it sent a `Features`.
        sent: Vec<u64>,
    }

    impl Phone {
        fn now(&self, at: u64) -> u64 {
            at + self.skew
        }
    }

    /// The tick of one phone, deciding with the same functions as `features_tick`.
    fn tick(from: &mut Phone, to: &mut Phone, at: u64, to_is_on: bool) {
        let now = from.now(at);
        let owed = from
            .store
            .answer_pending_contacts()
            .into_iter()
            .find(|(peer, _)| *peer == from.other);
        let answer = owed.is_some_and(|(_, raised)| {
            from.store.take_answer_pending(from.other);
            raised || from.store.answer_due(from.other, now)
        });
        if answer {
            from.store.mark_answer(from.other, now);
        } else if from.store.proof_fresh(from.other, now) {
            from.store.mark_answered(from.other);
            return;
        } else if from.store.ask_due(from.other, now) {
            from.store.mark_asked(from.other, now);
            from.store.mark_sent(from.other, now);
        } else {
            return;
        }
        from.sent.push(at);
        if to_is_on {
            let now = to.now(at);
            to.store.mark_proof(to.other, now);
            to.store.received(to.other, false, now);
        }
    }

    /// Ten days of two phones that reach each other only over the internet. `off` is the time
    /// phone B is switched off.
    fn simulate(name: &str, replies: [bool; 2], skews: [u64; 2], off: std::ops::Range<u64>) {
        let phone = |owner: u64, other: u64, index: usize| Phone {
            store: FeaturesThrottle::open(&scratch(&format!("{name}-{owner}")), peer(owner)),
            other: peer(other),
            skew: skews[index],
            sends_replies: replies[index],
            sent: Vec::new(),
        };
        let (mut a, mut b) = (phone(1, 2, 0), phone(2, 1, 1));
        let start = 1_000 * DAY_MS;
        // Both learned version 3 at the start (a nearby probe).
        a.store.mark_proof(a.other, a.now(start));
        b.store.mark_proof(b.other, b.now(start));
        for step in 0..(10 * DAY_MS / STEP) {
            let at = start + step * STEP;
            let b_is_on = !off.contains(&(at - start));
            tick(&mut a, &mut b, at, b_is_on);
            if b_is_on {
                tick(&mut b, &mut a, at, true);
                // Answers owed by the second tick go out in the same step.
                tick(&mut a, &mut b, at, true);
            }
            // A reply every 7 hours from each side that sends them.
            if step % 42 == 41 && b_is_on {
                for (from, to) in [(&a, &b), (&b, &a)] {
                    if from.sends_replies && from.store.proof_fresh(from.other, from.now(at)) {
                        to.store.mark_proof(to.other, to.now(at));
                    }
                }
            }
            // Away from the time B was off (and two days to recover), every reply keeps its
            // quote: both proofs are fresh.
            let since = at - start;
            if off.is_empty() || since < off.start || since >= off.end + 2 * DAY_MS {
                for phone in [&a, &b] {
                    assert!(
                        phone.store.proof_fresh(phone.other, phone.now(at)),
                        "{name}: stale at hour {}",
                        since / HOUR
                    );
                }
            }
        }
        // A phone that is off does not answer: then the four first questions fit in a day.
        let most = if off.is_empty() { 2 } else { 4 };
        for phone in [&a, &b] {
            for (index, at) in phone.sent.iter().enumerate() {
                let day = phone.sent[index..]
                    .iter()
                    .filter(|other| **other < at + DAY_MS)
                    .count();
                assert!(day <= most, "{name}: {day} sends inside a day");
            }
        }
        for owner in [1, 2] {
            let folder = scratch(&format!("{name}-{owner}"));
            let _ = std::fs::remove_dir_all(folder.parent().unwrap());
        }
    }

    /// Over ten days quotes stay on: no "every other day" gap and no loop.
    #[test]
    fn ten_days_over_the_internet_keep_both_proofs_fresh() {
        let none = 0..0;
        simulate("one-side", [false, true], [0, 0], none.clone());
        simulate("other-side", [true, false], [0, 0], none.clone());
        simulate("both", [true, true], [0, 0], none.clone());
        simulate("silent", [false, false], [0, 0], none.clone());
        simulate("clocks-apart", [false, true], [0, 17 * HOUR], none.clone());
        simulate("clocks-apart-2", [true, true], [53 * HOUR, 0], none.clone());
        simulate(
            "off-for-days",
            [false, true],
            [0, 0],
            3 * DAY_MS..6 * DAY_MS,
        );
        simulate(
            "off-and-apart",
            [true, false],
            [5 * HOUR, 0],
            2 * DAY_MS + 5 * HOUR..5 * DAY_MS,
        );
    }

    const SECOND: u64 = 1_000;

    /// A failed attempt is not a question; the next waits longer each time, up to a minute,
    /// and a route that comes back or anything heard from the contact asks at once.
    #[test]
    fn a_failed_attempt_backs_off_until_something_changes() {
        let store = FeaturesThrottle::open(&scratch("failed"), peer(1));
        let (id, mut at) = (OTHER(), NOW);
        for pause in [3, 6, 12, 24, 48, 60, 60] {
            store.mark_failed(id, at);
            assert!(!store.retry_due(id, at + pause * SECOND - 1), "{pause}");
            at += pause * SECOND;
            assert!(store.retry_due(id, at), "{pause}");
        }
        assert_eq!(store.asked(id), (0, 0));
        store.mark_failed(id, at);
        store.heard_from(id);
        assert!(store.retry_due(id, at));
        store.mark_failed(id, at);
        store.note_nearby(id, false, at);
        assert!(!store.retry_due(id, at));
        store.note_nearby(id, true, at);
        assert!(store.retry_due(id, at));
    }

    /// A phone of a pair in simulated time: what it saved of the other, and what it can do.
    struct Side {
        store: Arc<FeaturesThrottle>,
        /// The other's saved version here; `None` until something proved it.
        knows: u8,
        /// An app of 0.3.24 or older: asks nothing, answers a probe with 2, drops `Features`.
        old: bool,
        sent: Vec<u64>,
    }

    fn side(name: &str, old: bool) -> Side {
        Side {
            store: FeaturesThrottle::open(&scratch(name), peer(1)),
            knows: 0,
            old,
            sent: Vec::new(),
        }
    }

    const OTHER: fn() -> NodeId = || peer(2);
    const NOW: u64 = 1_000 * DAY_MS;

    /// One pass of one phone at `at`, mirroring `features_tick`: `nearby` means the probe
    /// asks, else `Features`. `reach` is whether the other phone is there at all.
    fn pass(from: &mut Side, to: &mut Side, at: u64, nearby: bool, reach: bool) {
        let id = OTHER();
        let now = NOW + at;
        if from.old {
            return;
        }
        if let Some((_, raised)) = from.store.answer_pending_contacts().first().copied() {
            from.store.take_answer_pending(id);
            if raised || from.store.answer_due(id, now) {
                from.store.mark_answer(id, now);
                from.sent.push(at);
                if reach && !to.old {
                    features_arrive(to, now);
                }
            }
        }
        if from.knows >= FEATURES_VERSION && from.store.proof_fresh(id, now) {
            from.store.mark_answered(id);
            return;
        }
        from.store.note_nearby(id, nearby && reach, now);
        // With no reach there is no speaking session over the internet either.
        if !reach || !from.store.ask_due(id, now) {
            return;
        }
        from.store.mark_asked(id, now);
        from.sent.push(at);
        if nearby {
            // The other sees the probe (and takes the hint), then answers it.
            if !to.old && to.knows < FEATURES_VERSION {
                to.store.hint_updated(id, now);
            }
            from.knows = if to.old { 2 } else { FEATURES_VERSION };
            from.store.mark_proof(id, now);
        } else {
            from.store.mark_sent(id, now);
            if !to.old {
                features_arrive(to, now);
            }
        }
    }

    fn features_arrive(to: &mut Side, now: u64) {
        let raised = to.knows < FEATURES_VERSION;
        to.knows = FEATURES_VERSION;
        to.store.mark_proof(OTHER(), now);
        to.store.received(OTHER(), raised, now);
    }

    /// Both phones pass every `FEATURES_TICK` from `from` to `until`.
    fn run(a: &mut Side, b: &mut Side, from: u64, until: u64, nearby: bool) {
        for at in (from..until).step_by(FEATURES_TICK.as_millis() as usize) {
            pass(a, b, at, nearby, true);
            pass(b, a, at, nearby, true);
        }
    }

    fn both_know(a: &Side, b: &Side) -> bool {
        a.knows >= FEATURES_VERSION && b.knows >= FEATURES_VERSION
    }

    /// A new pair knows each other within seconds, over both kinds of link, and then stops.
    #[test]
    fn a_new_pair_learns_at_once_and_goes_quiet() {
        for (nearby, most) in [(true, 1), (false, 2)] {
            let mut a = side("new-a", false);
            let mut b = side("new-b", false);
            // Both start in the same instant.
            run(&mut a, &mut b, 0, 9 * SECOND, nearby);
            assert!(both_know(&a, &b), "nearby {nearby}");
            run(&mut a, &mut b, 9 * SECOND, 20 * 60 * SECOND, nearby);
            assert!(
                a.sent.len() <= most && b.sent.len() <= most,
                "nearby {nearby}: {:?} {:?}",
                a.sent,
                b.sent
            );
        }
    }

    /// A phone that never answers (0.3.24 and older) gets four frames the first day and one a
    /// day after.
    #[test]
    fn a_silent_old_phone_costs_a_few_frames_a_day() {
        for nearby in [true, false] {
            let mut a = side("old-a", false);
            let mut b = side("old-b", true);
            run(&mut a, &mut b, 0, DAY_MS, nearby);
            assert_eq!(a.sent.len(), 4, "nearby {nearby}: {:?}", a.sent);
            run(&mut a, &mut b, DAY_MS, 3 * DAY_MS, nearby);
            assert_eq!(a.sent.len(), 6, "nearby {nearby}: {:?}", a.sent);
        }
    }

    /// Going out of reach and back every 30 seconds for an hour adds no frames.
    #[test]
    fn a_flapping_link_costs_nothing_more() {
        let mut a = side("flap-a", false);
        let mut b = side("flap-b", true);
        for at in (0..60 * 60 * SECOND).step_by(FEATURES_TICK.as_millis() as usize) {
            let reach = (at / (30 * SECOND)).is_multiple_of(2);
            pass(&mut a, &mut b, at, true, reach);
        }
        assert_eq!(a.sent.len(), 4, "{:?}", a.sent);
    }

    /// Back nearby after most of a day: asked again at once, not a day later.
    #[test]
    fn a_contact_back_after_twelve_hours_is_asked_again() {
        let mut a = side("back-a", false);
        let mut b = side("back-b", true);
        run(&mut a, &mut b, 0, 60 * 60 * SECOND, true);
        let back = 13 * 60 * 60 * SECOND;
        pass(&mut a, &mut b, back - 3 * SECOND, true, false);
        pass(&mut a, &mut b, back, true, true);
        assert_eq!(a.sent.len(), 5);
        assert_eq!(a.sent[4], back);
    }

    /// A phone updated minutes after it was asked: both know within seconds, the other phone
    /// keeps running. Over the internet the updated phone's `Features` is answered although
    /// one was just sent to it.
    #[test]
    fn an_updated_peer_is_known_within_seconds() {
        for nearby in [true, false] {
            let mut a = side("update-a", false);
            let mut b = side("update-b", true);
            run(&mut a, &mut b, 0, 2 * 60 * SECOND, nearby);
            assert!(a.knows < FEATURES_VERSION);
            let mut b = side("update-b-new", false);
            run(
                &mut a,
                &mut b,
                2 * 60 * SECOND,
                2 * 60 * SECOND + 9 * SECOND,
                nearby,
            );
            assert!(both_know(&a, &b), "nearby {nearby}");
            let so_far = (a.sent.len(), b.sent.len());
            run(&mut a, &mut b, 3 * 60 * SECOND, 30 * 60 * SECOND, nearby);
            assert_eq!((a.sent.len(), b.sent.len()), so_far, "nearby {nearby}");
        }
    }
}
