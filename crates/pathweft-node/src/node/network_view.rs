//! D-56: what a screen about the network shows, in one request, and whom to look for meanwhile.
//! Everything here is a hint for the person in front of the screen. Nothing is sent or refused
//! because of it.
use super::*;
use crate::outbox::Left;
use pathweft_core::discovery::{Code, LABEL_IDLE_MS, Path as FoundPath};
use std::collections::BTreeMap;

/// Whoever shows the screen, or the chat or page of one person, asks again within this time.
/// After that nobody is watching.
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
/// So many recent message moves are kept in memory, newest last in the ring.
const MOVES: usize = 20;
/// So many recent outgoing or incoming message IDs are remembered to avoid duplicate rows.
const MOVE_SEEN: usize = 512;
const VERSION: u8 = storage::version::NETWORK_VIEW;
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
    /// Specific Direct Wi-Fi transport (`wifi_aware` / `wifi_direct`) when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    transport: Option<AdapterTransport>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum MoveDir {
    Out,
    In,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum MoveOver {
    Bluetooth,
    Lan,
    DirectWifi,
    Internet,
    Other,
    Fixed,
    Mailbox,
}

impl MoveOver {
    pub(super) fn from_link_kind(kind: LinkKind) -> Self {
        match kind {
            LinkKind::Ble => Self::Bluetooth,
            LinkKind::Lan => Self::Lan,
            LinkKind::DirectWifi => Self::DirectWifi,
            LinkKind::Other => Self::Other,
        }
    }
}

#[derive(Clone, Serialize)]
struct Move {
    at_ms: u64,
    contact: NodeId,
    dir: MoveDir,
    #[serde(skip_serializing_if = "Option::is_none")]
    over: Option<MoveOver>,
    test: bool,
}

#[derive(Default)]
struct SeenIds {
    order: VecDeque<Uuid>,
    set: HashSet<Uuid>,
}

impl SeenIds {
    fn contains(&self, id: &Uuid) -> bool {
        self.set.contains(id)
    }

    fn insert(&mut self, id: Uuid) -> bool {
        if !self.set.insert(id) {
            return false;
        }
        if self.order.len() == MOVE_SEEN
            && let Some(oldest) = self.order.pop_front()
        {
            self.set.remove(&oldest);
        }
        self.order.push_back(id);
        true
    }
}

#[derive(Default)]
struct View {
    reached: BTreeMap<NodeId, u64>,
    unsaved: bool,
    /// Since when there is a path to each contact who has one.
    found: HashMap<NodeId, u64>,
    lately: VecDeque<Entry>,
    moves: VecDeque<Move>,
    moves_out_seen: SeenIds,
    moves_in_seen: SeenIds,
    watched_until: Option<Instant>,
    /// The people whose chat or page is open, each until the requests for them stop. Only
    /// contacts who are not blocked get here, so it is never longer than the list of contacts.
    persons: HashMap<NodeId, Instant>,
    /// When each contact was looked for, and whether that was the first time for this screen.
    looked_for: HashMap<NodeId, (Instant, bool)>,
    /// When an ordinary Look was sent for a contact over an authenticated direct link
    /// because the present path still went through others (E-137).
    direct_looked: HashMap<(LinkId, NodeId), Instant>,
    /// Direct Wi-Fi sub-transport per active discovery link, retained until LinkDown so
    /// `link_closed` keeps the same label after the adapter entry is removed from `rt.links`.
    link_transports: HashMap<LinkId, AdapterTransport>,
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

    fn record_move(&mut self, entry: Move) {
        if self.moves.len() == MOVES {
            self.moves.pop_front();
        }
        self.moves.push_back(entry);
    }

    fn reached(&mut self, contact: NodeId, now: u64) {
        self.reached.insert(contact, now);
        self.unsaved = true;
    }

    fn is_watched(&self) -> bool {
        self.watched_until
            .is_some_and(|until| Instant::now() < until)
    }

    /// The people whose chat or page is open now.
    fn watched_persons(&self) -> HashSet<NodeId> {
        let now = Instant::now();
        let open = self.persons.iter().filter(|(_, until)| now < **until);
        open.map(|(id, _)| *id).collect()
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
        LinkKind::DirectWifi => "direct_wifi",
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
        self.log("confirmed", Some(contact), None, None, None);
    }

    /// This node passed a packet on for others.
    pub(super) fn passed_on(&self) {
        self.log("passed_on", None, Some(1), None, None);
    }

    pub(super) fn moved_out(
        &self,
        message_id: Uuid,
        contact: NodeId,
        at_ms: u64,
        over: Option<MoveOver>,
        test: bool,
    ) {
        let mut view = self.view.lock().unwrap();
        if view.moves_in_seen.contains(&message_id) {
            return;
        }
        if view.moves_out_seen.insert(message_id) {
            view.record_move(Move {
                at_ms,
                contact,
                dir: MoveDir::Out,
                over,
                test,
            });
        }
    }

    pub(super) fn moved_in(
        &self,
        message_id: Uuid,
        contact: NodeId,
        over: Option<MoveOver>,
        test: bool,
    ) {
        self.moved_in_at(
            message_id,
            contact,
            outbox::now_ms().unwrap_or(0),
            over,
            test,
        );
    }

    pub(super) fn moved_in_at(
        &self,
        message_id: Uuid,
        contact: NodeId,
        at_ms: u64,
        over: Option<MoveOver>,
        test: bool,
    ) {
        let mut view = self.view.lock().unwrap();
        if view.moves_in_seen.insert(message_id) {
            view.record_move(Move {
                at_ms,
                contact,
                dir: MoveDir::In,
                over,
                test,
            });
        }
    }

    fn log(
        &self,
        what: &'static str,
        contact: Option<NodeId>,
        count: Option<u64>,
        over: Option<&'static str>,
        transport: Option<AdapterTransport>,
    ) {
        if let Ok(at_ms) = outbox::now_ms() {
            self.view.lock().unwrap().log(Entry {
                at_ms,
                what,
                contact,
                hops: None,
                count,
                over,
                transport,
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
            transport: None,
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

    pub(super) fn link_changed(
        &self,
        link: LinkId,
        kind: LinkKind,
        transport: Option<AdapterTransport>,
        opened: bool,
        log: bool,
    ) {
        let mut view = self.view.lock().unwrap();
        let transport = if opened {
            let transport = transport.filter(|_| kind == LinkKind::DirectWifi);
            if let Some(transport) = transport {
                view.link_transports.insert(link, transport);
            } else {
                view.link_transports.remove(&link);
            }
            transport
        } else {
            view.link_transports
                .remove(&link)
                .filter(|_| kind == LinkKind::DirectWifi)
        };
        if log && let Ok(at_ms) = outbox::now_ms() {
            view.log(Entry {
                at_ms,
                what: if opened { "link_opened" } else { "link_closed" },
                contact: None,
                hops: None,
                count: None,
                over: Some(over(kind)),
                transport,
            });
        }
    }

    /// A new neighbour may be the way to anybody.
    pub(super) fn new_neighbour(&self) {
        self.view.lock().unwrap().looked_for.clear();
    }

    /// Whether somebody looks at the Network screen, and whose chat or page is open.
    fn watched(&self) -> (bool, HashSet<NodeId>) {
        let view = self.view.lock().unwrap();
        (view.is_watched(), view.watched_persons())
    }

    /// Somebody looks at the screen now. If nobody did before, everything begins anew.
    fn watch(&self) {
        let mut view = self.view.lock().unwrap();
        if !view.is_watched() {
            view.looked_for.clear();
        }
        view.watched_until = Some(Instant::now() + WATCHED);
    }

    /// Somebody looks at one person now: their chat or their page is open. If nobody looked at
    /// them before, it begins anew for them.
    fn watch_person(&self, contact: NodeId) {
        let mut view = self.view.lock().unwrap();
        let now = Instant::now();
        view.persons.retain(|_, until| now < *until);
        if !view.persons.contains_key(&contact) {
            view.looked_for.remove(&contact);
        }
        view.persons.insert(contact, now + WATCHED);
    }
}

impl State {
    pub(super) fn discovery_link_kind(&self, link: LinkId) -> Option<LinkKind> {
        self.discovery
            .as_ref()?
            .engine
            .lock()
            .unwrap()
            .link_kind(link)
    }

    pub(super) fn note_left_move(
        &self,
        left: Option<outbox::LeftMove>,
        at_ms: u64,
        over: Option<MoveOver>,
    ) {
        if let Some(left) = left {
            self.view.moved_out(
                left.message_id,
                left.contact,
                at_ms,
                over,
                left.class == outbox::MoveClass::Check,
            );
        }
    }

    /// D-56: how a text leaves on a path that was found: its first link and its length, the
    /// estimate of the Network screen.
    pub(super) fn left_on_path(
        &self,
        destination: NodeId,
        link: LinkId,
        at_ms: u64,
    ) -> Option<Left> {
        let rt = self.discovery.as_ref()?;
        let engine = rt.engine.lock().unwrap();
        if let Some(path) = engine.path(destination).filter(|path| path.link == link) {
            return Some(Left::found(at_ms, path.kind, Some(path.hops)));
        }
        engine
            .link_kind(link)
            .map(|kind| Left::found(at_ms, kind, None))
    }

    /// D-56: how a group copy leaves on the link of a neighbour who proved to be the contact.
    pub(super) fn left_on_neighbour(&self, handle: &OutboundHandle, at_ms: u64) -> Left {
        let kind = handle.context().discovery_link().and_then(|link| {
            let rt = self.discovery.as_ref()?;
            rt.engine.lock().unwrap().link_kind(link)
        });
        let left = kind.map(|kind| Left::found(at_ms, kind, Some((1, 1))));
        left.unwrap_or(Left {
            at_ms,
            over: outbox::Over::Other,
            hops: Some([1, 1]),
        })
    }

    /// What one step of the engine did to the paths, from [`Discovery::routes`] before and after it.
    /// Those to a mailbox relay or a group member are not for the screen.
    pub(super) fn paths_changed(
        &self,
        before: &HashMap<NodeId, (Code, bool)>,
        after: &HashMap<NodeId, (Code, bool)>,
        before_spares: &HashMap<NodeId, Code>,
        lengths: &HashMap<NodeId, FoundPath>,
    ) {
        let person = |id: &NodeId| self.contact(id).is_some() && !self.is_blocked(id);
        let label =
            |routes: &HashMap<NodeId, (Code, bool)>, id| routes.get(id).map(|route| route.0);
        let renewed = after.keys().filter(|id| {
            label(before, id) != label(after, id)
                && label(after, id) != before_spares.get(id).copied()
        });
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
        let (flight_route_changed, changed_queries) = {
            let tracker = self.ble_flights.lock().unwrap();
            let flight = tracker
                .flights
                .iter()
                .any(|f| label(before, &f.destination) != label(after, &f.destination));
            let queries: Vec<(Uuid, QueriedRoute)> = tracker
                .queried_routes
                .iter()
                .filter(|(_, q)| label(before, &q.destination) != label(after, &q.destination))
                .map(|(mid, q)| (*mid, *q))
                .collect();
            (flight, queries)
        };
        if flight_route_changed {
            self.outbox_wake.notify_one();
        }
        if !changed_queries.is_empty() {
            let now = outbox::now_ms().unwrap_or(0);
            let mut plans = Vec::new();
            for (mid, q) in changed_queries {
                let Some(new_link) = self.current_route_link(q.destination) else {
                    continue;
                };
                if new_link == q.link {
                    continue;
                }
                let adapter_id = match self.discovery.as_ref().and_then(|rt| rt.target(new_link)) {
                    Some((DiscoveryTarget::Adapter { link_id, .. }, _)) => Some(link_id),
                    _ => None,
                };
                plans.push((mid, adapter_id));
            }
            if !plans.is_empty() {
                let mut to_promote = Vec::new();
                {
                    let mut tracker = self.ble_flights.lock().unwrap();
                    let mut per_link: HashMap<u64, usize> = HashMap::new();
                    for flight in &tracker.flights {
                        *per_link.entry(flight.link_id).or_default() += 1;
                    }
                    for (mid, adapter_id) in plans {
                        if tracker
                            .last_route_resend_ms
                            .get(&mid)
                            .is_some_and(|at| now.saturating_sub(*at) < 10_000)
                        {
                            continue;
                        }
                        if let Some(id) = adapter_id {
                            let used = per_link.get(&id).copied().unwrap_or(0);
                            if used >= BLE_MAX_INFLIGHT_PER_LINK {
                                continue;
                            }
                            *per_link.entry(id).or_default() += 1;
                        }
                        tracker.last_route_resend_ms.insert(mid, now);
                        to_promote.push(mid);
                    }
                }
                if !to_promote.is_empty() {
                    let mut outbox = self.outbox.lock().unwrap();
                    let mut promoted = 0usize;
                    for mid in to_promote {
                        if outbox.promote_after_route_change(mid, now).unwrap_or(false) {
                            promoted += 1;
                        }
                    }
                    drop(outbox);
                    if promoted > 0 {
                        self.outbox_wake.notify_one();
                    }
                }
            }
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
    /// watches the Network screen, everybody without a path, those whose distance is not known,
    /// and those who gave no sign of life for long. While the chat or the page of one person is
    /// open, that person by the same rules, and nobody else. The owner wants a path to everybody
    /// all the time and has decided to keep one only to the people they pick, later (D-57).
    fn whom_to_look_for(&self) -> Vec<NodeId> {
        let Some(rt) = self.discovery.as_ref() else {
            return Vec::new();
        };
        let (screen, persons) = self.view.watched();
        if !screen && persons.is_empty() {
            return Vec::new();
        }
        let mut people = self.people();
        if !screen {
            people.retain(|id| persons.contains(id));
        }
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

    /// A direct authenticated link to a contact whose present path still goes through others
    /// is worth one ordinary Look (E-137). Without a screen open nothing else looks for a
    /// contact that already has a path. Only the side that originally looked starts the new
    /// search, so only one side looks and the endpoint direction on both sides stays the same
    /// for a later fallback to the relay spare. At most one search per link and contact per
    /// `LOOK_AGAIN`, and at most one per tick, so many phones cannot cause a search storm.
    /// The discovery engine's own checks (E-126, E-127) still decide whether to keep the route.
    pub(super) fn next_direct_look(&self) -> Option<NodeId> {
        let rt = self.discovery.as_ref()?;
        let direct = self.links.direct_contacts_by_link();
        if direct.is_empty() {
            self.view.view.lock().unwrap().direct_looked.clear();
            return None;
        }
        let people: HashSet<_> = self.people().into_iter().collect();
        let fixed: HashSet<_> = {
            let router = self.router.lock().unwrap();
            people
                .iter()
                .filter(|id| router.next_hop(id).is_some())
                .copied()
                .collect()
        };
        let candidates: Vec<(LinkId, NodeId)> = {
            let engine = rt.engine.lock().unwrap();
            direct
                .iter()
                .filter_map(|(&link, &contact)| {
                    if !people.contains(&contact)
                        || fixed.contains(&contact)
                        || !engine.route_toward_target(contact)
                    {
                        return None;
                    }
                    let path = engine.path(contact)?;
                    // Already over this direct link, or known to be one hop: nothing to do.
                    (path.link != link && path.hops.0 > 1).then_some((link, contact))
                })
                .collect()
        };
        let now = Instant::now();
        let mut view = self.view.view.lock().unwrap();
        view.direct_looked
            .retain(|(link, contact), _| direct.get(link) == Some(contact));
        let chosen = candidates
            .into_iter()
            .filter(|key| {
                view.direct_looked
                    .get(key)
                    .is_none_or(|at| now >= *at + LOOK_AGAIN)
            })
            .min_by_key(|key| view.direct_looked.get(key).copied())?;
        view.direct_looked.insert(chosen, now);
        Some(chosen.1)
    }

    fn map_links(&self, allowed: &HashSet<NodeId>) -> Vec<Value> {
        let Some(rt) = &self.discovery else {
            return Vec::new();
        };
        // Independent snapshots. Never acquire the engine under either link lock.
        let open = rt.map_open_links();
        let bound: HashSet<_> = rt
            .engine
            .lock()
            .unwrap()
            .bound_links(rt.now())
            .into_iter()
            .collect();
        let direct = self.links.direct_contacts_by_link();
        open.into_iter()
            .map(|(link, kind, transport, same)| {
                let mut row =
                    json!({"key":link.0, "over":over(kind), "neighbour":bound.contains(&link)});
                if let Some(transport) = transport {
                    row["transport"] = json!(transport);
                }
                if let Some(same) = same {
                    row["same"] = json!(same.0);
                }
                if let Some(id) = direct.get(&link).filter(|id| allowed.contains(*id)) {
                    row["contact"] = json!(id);
                }
                row
            })
            .collect()
    }

    /// What a screen shows about the path to one person: a route set by hand, or a path that was
    /// found and is `certain` (see `CERTAIN_MS`), with since when there is one. Also whether a
    /// search for them runs now.
    fn shown_path(
        &self,
        id: &NodeId,
        certain: bool,
        since_ms: Option<u64>,
    ) -> (Option<Value>, bool) {
        if self.router.lock().unwrap().next_hop(id).is_some() {
            return (Some(json!({"over": "fixed"})), false);
        }
        let Some(rt) = &self.discovery else {
            return (None, false);
        };
        let (found, searching) = {
            let engine = rt.engine.lock().unwrap();
            (
                engine.path(*id).filter(|_| certain),
                engine.is_searching(*id),
            )
        };
        let path = found.map(|path| {
            let mut value =
                json!({"link": path.link.0, "over": over(path.kind), "hops": path.hops, "since_ms": since_ms});
            if path.kind == LinkKind::DirectWifi
                && let Some(transport) = rt.link_transport(path.link)
            {
                value["transport"] = json!(transport);
            }
            value
        });
        (path, searching)
    }

    /// Everything about the network for one screen. With `watching` somebody looks at it, and the
    /// node looks for people without a path until the requests stop. With `contact` only that
    /// person's row: their chat or their page is open, and with `watching` the node looks only
    /// for them, by the same rules.
    pub(super) fn network_view(
        &self,
        contact: Option<NodeId>,
        watching: bool,
        start: usize,
        after: Option<NodeId>,
    ) -> Value {
        let mut people = self.people();
        if let Some(contact) = contact {
            people.retain(|id| *id == contact);
            if watching && !people.is_empty() {
                self.view.watch_person(contact);
            }
        } else if watching {
            self.view.watch();
        }
        let now = outbox::now_ms().unwrap_or(0);
        let wanted: HashSet<_> = self.whom_to_look_for().into_iter().collect();
        // The last person on the preceding page may itself have disappeared.
        let start = after.map_or(start, |last| people.partition_point(|id| *id <= last));
        let next_start = (people.len() > start.saturating_add(PAGE)).then(|| start + PAGE);
        let waiting = self.outbox.lock().unwrap().waiting_texts(now);
        let allowed: Option<HashSet<NodeId>> =
            contact.is_none().then(|| people.iter().copied().collect());
        let (reached, certain, found, looked_for, lately, moves) = {
            let view = self.view.view.lock().unwrap();
            let certain = |id: &&NodeId| view.was_there(id, now, CERTAIN_MS);
            let certain: HashSet<_> = people.iter().filter(certain).copied().collect();
            let lately: Vec<_> = view.lately.iter().rev().cloned().collect();
            let moves: Option<Vec<Move>> = allowed.as_ref().map(|allowed| {
                view.moves
                    .iter()
                    .rev()
                    .filter(|m| allowed.contains(&m.contact))
                    .cloned()
                    .collect()
            });
            let (found, looked_for) = (view.found.clone(), view.looked_for.clone());
            (
                view.reached.clone(),
                certain,
                found,
                looked_for,
                lately,
                moves,
            )
        };
        let rows: Vec<Value> = people
            .iter()
            .skip(start)
            .take(PAGE)
            .map(|id| {
                let mut row = json!({"id": id});
                let since = found.get(id).copied();
                let (path, searching) = self.shown_path(id, certain.contains(id), since);
                if let Some(path) = path {
                    row["path"] = path;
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
                if let Some(note) = self.format_note(*id) {
                    row["format"] = json!(note);
                }
                // 5C (A11): an invitation to them can go over the internet (4.1 rules 1–3).
                // Shown only when true; no node lock is held here.
                if self.internet_membership(*id) {
                    row["internet_reachable"] = json!(true);
                } else if self.internet_contact_reach(*id) == Some("needs_update") {
                    // 5E: a binding exists but their app does not advertise group support.
                    // Never together with internet_reachable.
                    row["internet_needs_update"] = json!(true);
                }
                row
            })
            .collect();
        let mut view = json!({"since_ms": self.view.since_ms, "now_ms": now,
            "finds_paths": self.discovery.is_some(),
            "relay": self.router.lock().unwrap().relay_enabled(),
            "passed_on": self.counters.forwarded.load(Ordering::Relaxed),
            "people": rows, "lately": lately});
        if let Some(allowed) = allowed {
            view["links"] = json!(self.map_links(&allowed));
            if let Some(moves) = moves {
                view["moves"] = json!(moves);
            }
        }
        if let Some(next) = next_start {
            view["next_start"] = json!(next);
            view["next_after"] = json!(people[next - 1]);
        }
        view
    }

    /// The other members of `group` and whether each of them is in reach now, for a chat that
    /// shows one dot per member. A contact is in reach by the rule of the Network screen: a route
    /// set by hand, or a path that was found and that gave a sign of life in the last 10 minutes.
    /// A member who is no contact (group-only) is in reach while the person's route for them in
    /// this group is set and a link that is open now carries their proof of this group: the only
    /// way the node sends them anything. A blocked member never counts. Nobody is looked for
    /// because of this request.
    pub(super) fn group_reach(&self, group: NodeId) -> Result<Value> {
        self.ensure_not_personal("keep personal groups")?;
        let owner = self.identity.id();
        let members = self.groups.group_members(group).context("unknown group")?;
        // A group that the person left still lists the others, but nothing can be sent there.
        ensure!(members.contains(&owner), "not a member of this group");
        let pinned: HashSet<NodeId> = self.contacts.read().unwrap().keys().copied().collect();
        let now = outbox::now_ms().unwrap_or(0);
        let member_count = members.len();
        let mut rows = Vec::new();
        for id in members.into_iter().filter(|id| *id != owner) {
            let contact = pinned.contains(&id);
            let path_info = if self.is_blocked(&id) {
                None
            } else if contact {
                let certain = self
                    .view
                    .view
                    .lock()
                    .unwrap()
                    .was_there(&id, now, CERTAIN_MS);
                let (path, _) = self.shown_path(&id, certain, None);
                path.and_then(|path| {
                    let over = path["over"].as_str().map(str::to_owned)?;
                    let transport = path["transport"].as_str().map(str::to_owned);
                    Some((over, transport))
                })
            } else {
                let live = self.has_scoped_route(group, id) && self.scoped_proven(group, id);
                live.then(|| ("fixed".to_owned(), None))
            };
            let mut row = json!({"id": id, "contact": contact, "in_reach": path_info.is_some()});
            if let Some((over, transport)) = path_info {
                row["over"] = json!(over);
                if let Some(transport) = transport {
                    row["transport"] = json!(transport);
                }
            }
            // 5E: only with internet groups on, only for other members, and only when there is
            // something to say. No other lock is held here.
            if let Some(internet) = self.internet_group_member(group, id) {
                row["internet"] = json!(internet);
            }
            rows.push(row);
        }
        let in_reach = rows.iter().filter(|row| row["in_reach"] == true).count();
        let mut reach = json!({"total": rows.len(), "in_reach": in_reach, "members": rows});
        // 5E: above the size the internet lane allows, one note for the details screen. Members
        // keep their own label.
        let labels_internet = reach["members"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| matches!(row["internet"].as_str(), Some("reachable" | "needs_update")))
        });
        if member_count > 8 && labels_internet {
            reach["internet_over_limit"] = json!(true);
        }
        // Recheck the debt after inspecting the collection. The worker can
        // save its result and drop the collection during a reach query.
        let checking = self.checking_numbers(group);
        if checking || self.groups.unchecked_rejoin(group, owner).is_some() {
            reach["checking_numbers"] = json!(checking);
        }
        Ok(reach)
    }
}
