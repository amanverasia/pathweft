//! D-56: what a screen about the network shows, in one request, and whom to look for meanwhile.
//! Everything here is a hint for the person in front of the screen. Nothing is sent or refused
//! because of it.
use super::*;
use pathweft_core::discovery::{Code, LABEL_IDLE_MS, Path as FoundPath};
use std::collections::BTreeMap;

/// Whoever shows the screen asks again within this time. After that nobody is watching.
const WATCHED: Duration = Duration::from_secs(15);
/// A contact without a path is looked for this often while somebody watches.
const LOOK_AGAIN: Duration = Duration::from_secs(60);
/// Without a sign of life for this long, a path is worth nothing on the screen: the devices on the
/// way may have dropped it. This goes by the clock on the wall, because a phone's other timers
/// stand still while it sleeps.
const CERTAIN_MS: u64 = LABEL_IDLE_MS;
/// So long before that somebody is looked for again, so that the row need not change.
const LOOK_EARLY_MS: u64 = 120_000;
/// The log is short and only in memory.
const LATELY: usize = 50;
/// So many people fit one reply of the control socket.
const PAGE: usize = 100;
const VERSION: u8 = 1;
const MAX_FILE_BYTES: usize = 64 * 1024;

/// When each contact last proved that they are there: they answered a search, looked for us, or
/// anything else came from them. What was fetched from a mailbox does not count.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u8,
    owner: NodeId,
    reached: BTreeMap<NodeId, u64>,
}

/// One line of the log. It names contacts, but never a message, its text or a device in between.
#[derive(Clone, Serialize)]
struct Entry {
    at_ms: u64,
    what: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    contact: Option<NodeId>,
    /// For a new path: its length, if it is known already.
    #[serde(skip_serializing_if = "Option::is_none")]
    hops: Option<u8>,
    /// For packets that were passed on: how many in a row.
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<u64>,
    /// For a link to a device nearby.
    #[serde(skip_serializing_if = "Option::is_none")]
    over: Option<&'static str>,
}

#[derive(Default)]
struct View {
    reached: BTreeMap<NodeId, u64>,
    unsaved: bool,
    /// Since when there is a path to each contact who has one.
    found: HashMap<NodeId, u64>,
    lately: VecDeque<Entry>,
    watched_until: Option<Instant>,
    /// When each contact was looked for, and whether that was the first time for this screen.
    looked_for: HashMap<NodeId, (Instant, bool)>,
}

impl View {
    fn log(&mut self, entry: Entry) {
        if entry.what == "passed_on"
            && let Some(last) = self.lately.back_mut()
            && last.what == entry.what
        {
            last.at_ms = entry.at_ms;
            last.count = last.count.map(|count| count + 1);
            return;
        }
        if self.lately.len() == LATELY {
            self.lately.pop_front();
        }
        self.lately.push_back(entry);
    }

    fn reached(&mut self, contact: NodeId, now: u64) {
        self.reached.insert(contact, now);
        self.unsaved = true;
    }

    fn is_watched(&self) -> bool {
        self.watched_until
            .is_some_and(|until| Instant::now() < until)
    }

    /// Whether this contact gave a sign of life in the last `within` milliseconds.
    fn was_there(&self, contact: &NodeId, now: u64, within: u64) -> bool {
        let last = self.reached.get(contact);
        last.is_some_and(|at| now.saturating_sub(*at) < within)
    }
}

pub(super) struct NetworkView {
    path: PathBuf,
    owner: NodeId,
    since_ms: u64,
    view: Mutex<View>,
}

fn over(kind: LinkKind) -> &'static str {
    match kind {
        LinkKind::Ble => "bluetooth",
        LinkKind::Lan => "lan",
        LinkKind::Other => "other",
    }
}

impl NetworkView {
    pub(super) fn open(control: &Path, owner: NodeId) -> Result<Self> {
        let path = storage::state_path(control, ".reached.json")?;
        // Only a hint: a file that cannot be read must not keep the node from starting, nor from
        // saving a new one.
        let saved = storage::discard_private_temporary(&path, owner, MAX_FILE_BYTES)
            .and_then(|()| storage::read_private_json::<Saved>(&path, MAX_FILE_BYTES));
        if saved.is_err() {
            let _ = std::fs::remove_file(&path);
        }
        let saved = saved.ok().flatten();
        let reached = saved.filter(|file| file.version == VERSION && file.owner == owner);
        Ok(Self {
            path,
            owner,
            since_ms: outbox::now_ms().unwrap_or(0),
            view: Mutex::new(View {
                reached: reached.map(|file| file.reached).unwrap_or_default(),
                ..View::default()
            }),
        })
    }

    /// A contact has proved to be there, at this time.
    pub(super) fn reached(&self, contact: NodeId, at_ms: u64) {
        self.view.lock().unwrap().reached(contact, at_ms);
    }

    /// A receipt for a text of the person came from a contact.
    pub(super) fn confirmed(&self, contact: NodeId) {
        self.log("confirmed", Some(contact), None, None);
    }

    /// This node passed a packet on for others.
    pub(super) fn passed_on(&self) {
        self.log("passed_on", None, Some(1), None);
    }

    fn log(
        &self,
        what: &'static str,
        contact: Option<NodeId>,
        count: Option<u64>,
        over: Option<&'static str>,
    ) {
        if let Ok(at_ms) = outbox::now_ms() {
            self.view.lock().unwrap().log(Entry {
                at_ms,
                what,
                contact,
                hops: None,
                count,
                over,
            });
        }
    }

    /// Contacts whose path was found, with its length, and those whose path ended: `true` if it
    /// broke, `false` if it was only dropped because nobody used it.
    fn paths_changed(&self, found: &[(NodeId, Option<u8>)], ended: &[(NodeId, bool)]) {
        let Ok(at_ms) = outbox::now_ms() else {
            return;
        };
        let mut view = self.view.lock().unwrap();
        let entry = |what, contact: &NodeId, hops| Entry {
            at_ms,
            what,
            contact: Some(*contact),
            hops,
            count: None,
            over: None,
        };
        for (contact, broke) in ended {
            view.found.remove(contact);
            if *broke {
                view.log(entry("path_lost", contact, None));
            }
        }
        for (contact, hops) in found {
            view.found.insert(*contact, at_ms);
            view.log(entry("path_found", contact, *hops));
        }
    }

    pub(super) fn link_changed(&self, kind: LinkKind, opened: bool) {
        let what = if opened { "link_opened" } else { "link_closed" };
        self.log(what, None, None, Some(over(kind)));
    }

    /// A new neighbour may be the way to anybody.
    pub(super) fn new_neighbour(&self) {
        self.view.lock().unwrap().looked_for.clear();
    }

    fn is_watched(&self) -> bool {
        self.view.lock().unwrap().is_watched()
    }

    /// Somebody looks at the screen now. If nobody did before, everything begins anew.
    fn watch(&self) {
        let mut view = self.view.lock().unwrap();
        if !view.is_watched() {
            view.looked_for.clear();
        }
        view.watched_until = Some(Instant::now() + WATCHED);
    }
}

impl State {
    /// What one step of the engine did to the paths, from [`Discovery::routes`] before and after it.
    /// Those to a mailbox relay or a group member are not for the screen.
    pub(super) fn paths_changed(
        &self,
        before: &HashMap<NodeId, (Code, bool)>,
        after: &HashMap<NodeId, (Code, bool)>,
        lengths: &HashMap<NodeId, FoundPath>,
    ) {
        let person = |id: &NodeId| self.contact(id).is_some() && !self.is_blocked(id);
        let label =
            |routes: &HashMap<NodeId, (Code, bool)>, id| routes.get(id).map(|route| route.0);
        let renewed = after
            .keys()
            .filter(|id| label(before, id) != label(after, id));
        let now = outbox::now_ms().unwrap_or(0);
        for id in renewed.filter(|id| person(id)) {
            self.view.reached(*id, now);
        }
        let length = |path: &FoundPath| path.length_is_known().then_some(path.hops.0);
        let found: Vec<_> = lengths
            .iter()
            .filter(|(id, _)| person(id))
            .map(|(id, path)| (*id, length(path)))
            .collect();
        let ended: Vec<_> = before
            .iter()
            .filter(|(id, _)| !after.contains_key(id) && person(id))
            .map(|(id, (_, unused))| (*id, !unused))
            .collect();
        if !found.is_empty() || !ended.is_empty() {
            self.view.paths_changed(&found, &ended);
        }
    }

    /// Save when the contacts were last reached, if that changed. It is about minutes, so once a
    /// minute and at the end are enough.
    pub(super) fn save_reached(&self) {
        let pinned = self.contacts.read().unwrap().clone();
        let reached = {
            let mut view = self.view.view.lock().unwrap();
            if !std::mem::take(&mut view.unsaved) {
                return;
            }
            view.reached.retain(|id, _| pinned.contains_key(id));
            view.reached.clone()
        };
        let (version, owner) = (VERSION, self.view.owner);
        let saved = serde_json::to_vec(&Saved {
            version,
            owner,
            reached,
        })
        .map_err(anyhow::Error::from)
        .and_then(|b| storage::write_private_state(&self.view.path, owner, &b, MAX_FILE_BYTES));
        if saved.is_err() {
            self.view.view.lock().unwrap().unsaved = true;
        }
    }

    /// The contacts of the person, without those that they blocked.
    fn people(&self) -> Vec<NodeId> {
        let blocked = self.blocks.lock().unwrap().list();
        let pinned = self.contacts.read().unwrap();
        let mut people: Vec<_> = pinned.keys().copied().collect();
        people.retain(|id| !blocked.contains(id));
        people.sort();
        people
    }

    /// Whom a search is worth for, apart from those that something waits for (see
    /// `waiting_contacts`). **This is the only place that decides it.** For now: while somebody
    /// watches, everybody without a path, those whose distance is not known, and those who gave no
    /// sign of life for long. The owner wants a path to everybody all the time and has not decided
    /// how (D-57).
    fn whom_to_look_for(&self) -> Vec<NodeId> {
        let Some(rt) = self.discovery.as_ref().filter(|_| self.view.is_watched()) else {
            return Vec::new();
        };
        let mut people = self.people();
        {
            let router = self.router.lock().unwrap();
            people.retain(|id| router.next_hop(id).is_none());
        }
        let now = outbox::now_ms().unwrap_or(0);
        let recently: HashSet<_> = {
            let view = self.view.view.lock().unwrap();
            let there = |id: &&NodeId| view.was_there(id, now, CERTAIN_MS - LOOK_EARLY_MS);
            people.iter().filter(there).copied().collect()
        };
        let heard = |id: &NodeId| recently.contains(id);
        let engine = rt.engine.lock().unwrap();
        if engine.neighbour_count(rt.now()) == 0 {
            return Vec::new(); // Nobody there to ask. A neighbour that comes makes all of them due.
        }
        people.retain(|id| {
            !engine.path(*id).is_some_and(|path| path.length_is_known()) || !heard(id)
        });
        people
    }

    /// The next one to look for, if it is time. Called at every tick, so the searches are spread.
    pub(super) fn next_to_look_for(&self) -> Option<NodeId> {
        let people = self.whom_to_look_for();
        let now = Instant::now();
        let mut view = self.view.view.lock().unwrap();
        let last = |id: &NodeId| view.looked_for.get(id).map(|(at, _)| *at);
        let due = people
            .into_iter()
            .filter(|id| last(id).is_none_or(|at| now >= at + LOOK_AGAIN))
            .min_by_key(last)?;
        let first = last(&due).is_none();
        view.looked_for.insert(due, (now, first));
        Some(due)
    }

    /// Everything about the network for one screen. With `watching` somebody looks at it, and the
    /// node looks for people without a path until the requests stop.
    pub(super) fn network_view(&self, watching: bool, start: usize) -> Value {
        if watching {
            self.view.watch();
        }
        let now = outbox::now_ms().unwrap_or(0);
        let wanted: HashSet<_> = self.whom_to_look_for().into_iter().collect();
        let people = self.people();
        let next_start = (people.len() > start.saturating_add(PAGE)).then(|| start + PAGE);
        let waiting = self.outbox.lock().unwrap().waiting_texts(now);
        let (reached, certain, found, looked_for, lately) = {
            let view = self.view.view.lock().unwrap();
            let certain = |id: &&NodeId| view.was_there(id, now, CERTAIN_MS);
            let certain: HashSet<_> = people.iter().filter(certain).copied().collect();
            let lately: Vec<_> = view.lately.iter().rev().cloned().collect();
            let (found, looked_for) = (view.found.clone(), view.looked_for.clone());
            (view.reached.clone(), certain, found, looked_for, lately)
        };
        let rows: Vec<Value> = people
            .iter()
            .skip(start)
            .take(PAGE)
            .map(|id| {
                let mut row = json!({"id": id});
                let fixed = self.router.lock().unwrap().next_hop(id).is_some();
                let mut searching = false;
                if fixed {
                    row["path"] = json!({"over": "fixed"});
                } else if let Some(rt) = &self.discovery {
                    let engine = rt.engine.lock().unwrap();
                    searching = engine.is_searching(*id);
                    if let Some(path) = engine.path(*id).filter(|_| certain.contains(id)) {
                        row["path"] = json!({"over": over(path.kind), "hops": path.hops,
                            "since_ms": found.get(id)});
                    }
                }
                // Only the first search for this screen. The later ones are nothing to wait for.
                let first = looked_for
                    .get(id)
                    .is_none_or(|(_, first)| *first && searching);
                if row.get("path").is_none() && wanted.contains(id) && first {
                    row["looking"] = json!(true);
                }
                if let Some(at) = reached.get(id) {
                    row["reached_ms"] = json!(at);
                }
                if let Some(count) = waiting.get(id) {
                    row["waiting"] = json!(count);
                }
                row
            })
            .collect();
        let mut view = json!({"since_ms": self.view.since_ms, "now_ms": now,
            "finds_paths": self.discovery.is_some(),
            "relay": self.router.lock().unwrap().relay_enabled(),
            "passed_on": self.counters.forwarded.load(Ordering::Relaxed),
            "people": rows, "lately": lately});
        if let Some(next) = next_start {
            view["next_start"] = json!(next);
        }
        view
    }
}
