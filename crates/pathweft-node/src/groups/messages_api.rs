//! The locked entry points to the group message store and its place in the group lifecycle
//! (E-7 group messages, GM-R12, GM-R13).
//!
//! Every call takes the same locks as a membership change and in the same order: the node's
//! operation guard (shared), the state lock, then the group's transaction lock, and then does its
//! file work on a blocking thread. The block list is asked once, after the group lock is held
//! and before the thread starts. The group-only intake (`message_intake_scoped`, step 3b) also
//! asks its authorization predicate under the group lock; the predicate takes the block-list and
//! route mutexes briefly, one after the other and never together, and releases each before the
//! file work starts.
#[cfg(test)]
use super::messages::Sent;
use super::messages::{
    self, CatchupMeta, Clock, Entry, Env, Intake, Membership, MessageStore, Served, ServedCatchup,
    SyncInput,
};
use super::{Group, GroupFile, Groups, STATE_BYTES, group_file_id, keys, message_outbox, storage};
use anyhow::{Context, Result, ensure};
use pathweft_core::PublicKey;
use pathweft_core::group::{Event, EventId, MessageFingerprint, MessageId, peek_author};
use pathweft_core::{Identity, NodeId};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The folder of the message stores, beside the control socket.
pub(crate) fn directory(control: &Path) -> Result<PathBuf> {
    storage::state_path(control, ".group-messages")
}

/// Group IDs in a membership, message or outbox directory. Only canonical
/// filenames count, including when their contents are unreadable (GM-R12).
pub(crate) fn stored_groups(directory: &Path) -> Result<Vec<NodeId>> {
    let mut found = Vec::new();
    match std::fs::read_dir(directory) {
        Ok(entries) => {
            for entry in entries {
                if let Some(id) = group_file_id(&entry?.path()) {
                    found.push(id);
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(found)
}

/// Remove the leftovers of writes a crash interrupted (`<group>.json.tmp-<owner>`). The stores
/// themselves are never touched. Returns how many were removed.
pub(super) fn discard_temporaries(directory: &Path, owner: NodeId) -> Result<usize> {
    let suffix = format!(".json.tmp-{owner}");
    let mut removed = 0;
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let name = entry?.file_name();
        let Some(group) = name
            .to_str()
            .and_then(|name| name.strip_suffix(suffix.as_str()))
            .and_then(|stem| group_file_id(Path::new(&format!("{stem}.json"))))
        else {
            continue;
        };
        storage::discard_private_temporary(
            &directory.join(messages::file_name(group)),
            owner,
            messages::MAX_STORE_BYTES,
        )?;
        removed += 1;
    }
    Ok(removed)
}

/// Count each group's message state once, even if an interrupted forget
/// left just the outbox. The public-relay check never opens the files.
pub(crate) fn saved_stores(control: &Path) -> Result<usize> {
    let mut groups: BTreeSet<_> = stored_groups(&directory(control)?)?.into_iter().collect();
    groups.extend(stored_groups(&message_outbox::GroupOutboxes::directory(
        control,
    )?)?);
    Ok(groups.len())
}

/// Each actual exit starts a new period. A member's period is named by the
/// set of effective exits (Remove or Leave events) the resolution applied to
/// them, so concurrent adds can change the winning introduction without
/// interrupting membership, while an exit accepted in one view but rejected
/// in another never makes two different periods look alike.
pub(crate) type MembershipPeriods = BTreeMap<NodeId, BTreeSet<EventId>>;

pub(crate) fn membership_periods(
    resolution: &pathweft_core::group::Resolution,
) -> MembershipPeriods {
    let mut periods: MembershipPeriods = resolution
        .members
        .keys()
        .map(|id| (*id, BTreeSet::new()))
        .collect();
    for (event, effect) in &resolution.membership_effects {
        if let pathweft_core::group::Report::MemberRemoved { member, .. } = effect
            && let Some(period) = periods.get_mut(member)
        {
            period.insert(*event);
        }
    }
    periods
}

/// A bounded view of one group's membership and message catalog for catch-up (§4.2).
pub(crate) struct CatchupSnapshot {
    pub(crate) revision: u64,
    pub(crate) current_periods: MembershipPeriods,
    pub(crate) events: Vec<Event>,
    pub(crate) checked: Vec<EventId>,
    pub(crate) catalog: Vec<CatchupMeta>,
    pub(crate) held: BTreeSet<MessageFingerprint>,
}

/// Compare committed references once after a walk or local store change. A
/// page projection does not need to compute or retain this information.
pub(crate) struct CatchupEvidence {
    pub(crate) held: BTreeSet<MessageFingerprint>,
    pub(crate) missing_references: BTreeMap<MessageFingerprint, usize>,
    pub(crate) witnessed: BTreeSet<MessageFingerprint>,
}

/// The clock the store may trust: a wall time below the clock floor (an unset clock) is no time
/// at all, and age expiry waits out the start grace of running time (as the app expiry does).
pub(super) fn clock_from(wall: Option<u64>, running: std::time::Duration) -> Clock {
    Clock {
        wall: wall.filter(|wall| *wall >= crate::sessions::CLOCK_SET_MS),
        grace_over: running >= crate::inbox::APP_EXPIRY_START_GRACE,
    }
}

impl Groups {
    fn message_path(&self, group: NodeId) -> PathBuf {
        self.messages_directory.join(messages::file_name(group))
    }

    fn message_clock(&self) -> Clock {
        clock_from(crate::outbox::now_ms().ok(), self.started.elapsed())
    }

    /// Serialize a live decision with the message store commit, including repair
    /// after a crash or a failed outbox save. Never keep this guard over a dial
    /// or network write. Only a fresh enqueue needs positive evidence of the
    /// item: an already queued copy can outlive ordinary history retention.
    pub(crate) async fn live_message_guard(
        &self,
        owner: NodeId,
        group: NodeId,
        enqueue: Option<MessageId>,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        let operation_guard = self.operations.clone().read_owned().await;
        let state_lock = self.state_lock.upgrade().context("node is stopping")?;
        let guard = self.group_lock(group).lock_owned().await;
        let path = self.message_path(group);
        let limits = self.message_limits;
        let boxes = Arc::clone(&self.message_outboxes);
        tokio::task::spawn_blocking(move || {
            let _operation_guard = operation_guard;
            let _state_lock = state_lock;
            MessageStore::check_live(&path, owner, group, limits, &boxes, enqueue)?;
            Ok(guard)
        })
        .await?
    }

    /// The synchronous session repair pass must not wait on another transaction
    /// while holding a contact lock. A busy group is retried by the Hello driver.
    pub(crate) fn try_live_message_guard(
        &self,
        owner: NodeId,
        group: NodeId,
    ) -> Result<Option<tokio::sync::OwnedMutexGuard<()>>> {
        let Ok(guard) = self.group_lock(group).try_lock_owned() else {
            return Ok(None);
        };
        MessageStore::check_live(
            &self.message_path(group),
            owner,
            group,
            self.message_limits,
            &self.message_outboxes,
            None,
        )?;
        Ok(Some(guard))
    }

    /// Is there a saved message history of `group` that cannot be loaded?
    pub(crate) async fn message_history_unreadable(&self, owner: NodeId, group: NodeId) -> bool {
        let (path, limits) = (self.message_path(group), self.message_limits);
        tokio::task::spawn_blocking(move || {
            MessageStore::open(&path, owner, group, limits).is_err()
        })
        .await
        .unwrap_or(false)
    }

    /// Stop the waiting copies of `group` and erase their text, without its history. Retractions
    /// are still delivered.
    pub(crate) async fn suppress_waiting_text(&self, group: NodeId) -> Result<()> {
        let operation_guard = self.operations.clone().read_owned().await;
        let state_lock = self.state_lock.upgrade().context("node is stopping")?;
        let guard = self.group_lock(group).lock_owned().await;
        let boxes = Arc::clone(&self.message_outboxes);
        tokio::task::spawn_blocking(move || {
            let _guards = (guard, operation_guard, state_lock);
            boxes.lock().unwrap().suppress_all(group)
        })
        .await?
    }

    /// Run `work` on the group's message store with its membership evidence. `hidden` is asked
    /// after the group lock is held; its answer says whether the item's author is blocked.
    pub(crate) async fn message_job<T, W>(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        hidden: impl FnOnce() -> bool,
        work: W,
    ) -> Result<T>
    where
        T: Send + 'static,
        W: FnOnce(&mut MessageStore, &mut Env, &Path) -> Result<T> + Send + 'static,
    {
        ensure!(
            !self.public_relay,
            "{}; this node cannot keep personal groups while public_relay is on",
            crate::node::PUBLIC_RELAY_DEDICATED_ONLY
        );
        let operation_guard = self.operations.clone().read_owned().await;
        let state_lock = self.state_lock.upgrade().context("node is stopping")?;
        ensure!(self.held.lock().unwrap().contains(&group), "unknown group");
        let guard = self.group_lock(group).lock_owned().await;
        let author_blocked = hidden();
        let clock = self.message_clock();
        let (membership_path, store_path, directory, limits) = (
            self.directory.join(format!("{group}.json")),
            self.message_path(group),
            self.messages_directory.clone(),
            self.message_limits,
        );
        let note = self.admission.message_note(group);
        let boxes = Arc::clone(&self.message_outboxes);
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let _operation_guard = operation_guard;
            let _state_lock = state_lock;
            let file: GroupFile = storage::read_private_json(&membership_path, STATE_BYTES)?
                .context("this group has no membership file")?;
            let mut log = Group::load(Some(file), identity.id(), group)?;
            log.recompute(*group.as_bytes());
            let mut membership = Membership::new(group, &log);
            storage::private_directory(&directory)?;
            let mut store = MessageStore::open(&store_path, identity.id(), group, limits)?;
            store.bind_outboxes(boxes)?;
            if let Some(note) = note {
                store.raise_seq_above(note);
            }
            let blocked = move |_: &NodeId| author_blocked;
            let mut env = Env {
                identity: &identity,
                membership: &mut membership,
                clock,
                blocked: &blocked,
                catchup: false,
                witness_members: None,
            };
            work(&mut store, &mut env, &store_path)
        })
        .await?
    }

    /// Check the actual signed history again under the group lock. Only signing
    /// uses the peer floor: reading, receiving and repairing outboxes must not
    /// turn a report into a local reservation or a forget watermark.
    pub(crate) async fn signing_job<T: Send + 'static>(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        work: impl FnOnce(&mut MessageStore, &mut Env, &Path) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let admission = Arc::clone(&self.admission);
        self.message_job(
            identity,
            group,
            || false,
            move |store, env, path| {
                let rejoin = super::admission::rejoins(env.membership.resolution)
                    .get(&env.identity.id())
                    .copied();
                store.raise_seq_above(admission.signing_floor(group, rejoin)?);
                work(store, env, path)
            },
        )
        .await
    }

    /// Arm the thread-local crash point on the same blocking thread as the
    /// real signing transaction, after its reservation but before signing.
    #[cfg(test)]
    pub(crate) async fn interrupt_after_number_test(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
    ) -> Result<Sent> {
        self.signing_job(identity, group, |store, env, path| {
            super::messages::crash::arm("seq:after");
            let result =
                store.send_message(path, env, [9; pathweft_core::group::SALT_BYTES], "cut");
            super::messages::crash::disarm();
            result
        })
        .await
    }

    /// Test helpers for signing an item without enqueueing it.
    #[cfg(test)]
    pub(crate) async fn message_send(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        text: String,
    ) -> Result<Sent> {
        self.signing_job(identity, group, move |store, env, path| {
            store.send_text(path, env, &text, Default::default())
        })
        .await
    }

    #[cfg(test)]
    pub(crate) async fn message_retract(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        target: MessageId,
    ) -> Result<Sent> {
        self.signing_job(identity, group, move |store, env, path| {
            store.send_retract(path, env, target)
        })
        .await
    }

    /// Keep one item received from a group-only member. `authorized` is asked AFTER the group's
    /// lock is held and the save happens under the same lock, so a revocation that lands while the
    /// intake waited (a route cleared, a block, a removal) leaves the store untouched: `None`. A
    /// group-only author is never "blocked" here: the blocked-contact stub belongs to pinned
    /// contacts only, and `authorized` is false for a blocked peer.
    pub(crate) async fn message_intake_scoped(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        wire: Vec<u8>,
        authorized: impl FnOnce() -> bool,
    ) -> Result<Option<Intake>> {
        let allowed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let asked = Arc::clone(&allowed);
        self.message_job(
            identity,
            group,
            move || {
                asked.store(authorized(), std::sync::atomic::Ordering::SeqCst);
                false
            },
            move |store, env, path| {
                if !allowed.load(std::sync::atomic::Ordering::SeqCst) {
                    return Ok(None);
                }
                store.intake(path, env, &wire).map(Some)
            },
        )
        .await
    }

    /// Verify and keep one item received from another member. `blocked` asks the owner's block
    /// list about the item's author; it is asked after the group lock is held.
    pub(crate) async fn message_intake(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        wire: Vec<u8>,
        blocked: impl Fn(&NodeId) -> bool + Send,
    ) -> Result<Intake> {
        let author = peek_author(&wire);
        self.message_job(
            identity,
            group,
            || author.is_some_and(|author| blocked(&author)),
            move |store, env, path| store.intake(path, env, &wire),
        )
        .await
    }

    /// Verify and keep a text-free stub with the retract that covers it (catch-up).
    pub(crate) async fn message_intake_stub(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        stub: Vec<u8>,
        retract: Vec<u8>,
        blocked: impl Fn(&NodeId) -> bool + Send,
    ) -> Result<Intake> {
        let author = peek_author(&stub);
        self.message_job(
            identity,
            group,
            || author.is_some_and(|author| blocked(&author)),
            move |store, env, path| store.intake_retracted_stub(path, env, &stub, &retract),
        )
        .await
    }

    /// Every stored record in arrival order.
    pub(crate) async fn message_entries(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
    ) -> Result<Vec<Entry>> {
        let reader = Arc::clone(&identity);
        self.message_job(
            identity,
            group,
            || false,
            move |store, _, _| store.entries(&reader),
        )
        .await
    }

    pub(crate) async fn chat_message(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        blocked: Vec<NodeId>,
        message: MessageId,
    ) -> Result<messages::ChatRow> {
        self.message_job(
            identity,
            group,
            || false,
            move |store, env, _| store.chat_message(env.identity, &blocked, message),
        )
        .await
    }

    /// One page in chat order (E-72). `since`: see [`messages::ChatPage::earlier`]. `return_gaps`:
    /// see [`messages::ChatPage::return_gaps`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn chat_page(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        blocked: Vec<NodeId>,
        start: usize,
        limit: usize,
        since: Option<MessageId>,
        return_gaps: bool,
    ) -> Result<messages::ChatPage> {
        self.message_job(
            identity,
            group,
            || false,
            move |store, env, _| {
                // Only the built-in chat shows return dividers (E-83 L6); other readers skip the work.
                store.chat_page(
                    env.identity,
                    &blocked,
                    start,
                    limit,
                    since,
                    return_gaps.then_some(env.membership),
                )
            },
        )
        .await
    }

    pub(crate) async fn chat_activity(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        blocked: Vec<NodeId>,
    ) -> Result<(Option<messages::ChatRow>, Vec<MessageId>, Option<u64>)> {
        self.message_job(
            identity,
            group,
            || false,
            move |store, env, _| store.chat_activity(env.identity, &blocked),
        )
        .await
    }

    /// What catch-up may serve for one ID.
    pub(crate) async fn message_served(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        id: MessageId,
    ) -> Result<Option<Served>> {
        let reader = Arc::clone(&identity);
        self.message_job(
            identity,
            group,
            || false,
            move |store, _, _| store.served(&reader, &id),
        )
        .await
    }

    /// The highest retained author-signed item of `author` for a number reply.
    pub(crate) async fn message_catchup_number(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        author: NodeId,
    ) -> Result<Option<(bool, Vec<u8>)>> {
        self.message_job(
            identity,
            group,
            || false,
            move |store, _, _| Ok(store.catchup_highest_author(author)),
        )
        .await
    }

    /// Tests only: fill the store with already signed items in one transaction (used to build
    /// a full 512-record catch-up catalog without hundreds of file syncs).
    #[cfg(test)]
    pub(crate) async fn message_seed_catchup_test(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        inputs: Vec<SyncInput>,
    ) -> Result<usize> {
        self.message_job(
            identity,
            group,
            || false,
            move |store, env, path| {
                let outcomes = store.intake_sync_batch(path, env, &inputs)?;
                Ok(outcomes.len())
            },
        )
        .await
    }

    /// Apply the 30-day rule and the limits now. Returns how many records were removed.
    pub(crate) async fn message_expire(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
    ) -> Result<usize> {
        self.message_job(
            identity,
            group,
            || false,
            |store, env, path| store.expire(path, env.clock),
        )
        .await
    }

    /// Does the group's message store hold the item `delivery` names for the owner? (Receipt
    /// queries, step 3a.)
    pub(crate) async fn message_holds_delivery(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        delivery: uuid::Uuid,
    ) -> Result<bool> {
        let owner = identity.id();
        self.message_job(
            identity,
            group,
            || false,
            move |store, _, _| Ok(store.holds_delivery(owner, delivery)),
        )
        .await
    }

    /// The owner's own items above `after` (the restart repair of the send commit).
    pub(crate) async fn message_own_items_after(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        after: u64,
    ) -> Result<Vec<messages::OwnItem>> {
        let reader = Arc::clone(&identity);
        self.message_job(
            identity,
            group,
            || false,
            move |store, _, _| store.own_items_after(&reader, after),
        )
        .await
    }

    /// A bounded snapshot for catch-up projection: membership revision, current members, the
    /// remembered signed events and checked-event seeds for historical views, the servable
    /// catalog metadata and the fingerprints the store already holds (§4.2).
    pub(crate) async fn message_catchup_snapshot(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
    ) -> Result<CatchupSnapshot> {
        ensure!(
            !self.public_relay,
            "{}; this node cannot keep personal groups while public_relay is on",
            crate::node::PUBLIC_RELAY_DEDICATED_ONLY
        );
        let operation_guard = self.operations.clone().read_owned().await;
        let state_lock = self.state_lock.upgrade().context("node is stopping")?;
        ensure!(self.held.lock().unwrap().contains(&group), "unknown group");
        let guard = self.group_lock(group).lock_owned().await;
        let (membership_path, store_path, limits) = (
            self.directory.join(format!("{group}.json")),
            self.message_path(group),
            self.message_limits,
        );
        let revision = self
            .known
            .lock()
            .unwrap()
            .get(&group)
            .map_or(0, |known| known.revision);
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let _operation_guard = operation_guard;
            let _state_lock = state_lock;
            let file: GroupFile = storage::read_private_json(&membership_path, STATE_BYTES)?
                .context("this group has no membership file")?;
            let mut log = Group::load(Some(file), identity.id(), group)?;
            log.recompute(*group.as_bytes());
            let store = MessageStore::open(&store_path, identity.id(), group, limits)?;
            let current_periods = membership_periods(&log.resolution);
            let events: Vec<Event> = log.held.values().map(|held| held.event.clone()).collect();
            let checked: Vec<EventId> = log
                .held
                .values()
                .filter(|held| held.signature_checked)
                .map(|held| held.event.id())
                .collect();
            let catalog = store.catchup_catalog();
            let held = store.catchup_held();
            Ok(CatchupSnapshot {
                revision,
                current_periods,
                events,
                checked,
                catalog,
                held,
            })
        })
        .await?
    }

    pub(crate) async fn message_catchup_evidence(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        waiting: BTreeSet<MessageFingerprint>,
        eligible: BTreeSet<NodeId>,
    ) -> Result<CatchupEvidence> {
        self.message_job(
            identity,
            group,
            || false,
            move |store, env, _| {
                let held = store.catchup_held();
                let missing_references = store.catchup_missing_references(&held);
                let witnessed = waiting
                    .into_iter()
                    .filter(|fp| store.has_witness(env.membership, &eligible, *fp))
                    .collect();
                Ok(CatchupEvidence {
                    held,
                    missing_references,
                    witnessed,
                })
            },
        )
        .await
    }

    /// Apply one Sync reply's items in a single store transaction after the caller's historical
    /// checks. `authors` are asked of the block list under the group lock; `current_members` and
    /// `expected_revision` are rechecked under that lock so a changed membership discards the
    /// stale reply without writing (`None`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn message_sync_intake(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        authors: Vec<NodeId>,
        blocked: impl Fn(&NodeId) -> bool + Send,
        approved: impl Fn(&NodeId) -> bool + Send,
        inputs: Vec<SyncInput>,
        expected_revision: u64,
        authorized: Option<Box<dyn FnOnce() -> bool + Send + '_>>,
    ) -> Result<Option<Vec<Intake>>> {
        ensure!(
            !self.public_relay,
            "{}; this node cannot keep personal groups while public_relay is on",
            crate::node::PUBLIC_RELAY_DEDICATED_ONLY
        );
        let operation_guard = self.operations.clone().read_owned().await;
        let state_lock = self.state_lock.upgrade().context("node is stopping")?;
        ensure!(self.held.lock().unwrap().contains(&group), "unknown group");
        let guard = self.group_lock(group).lock_owned().await;
        if authorized.is_some_and(|check| !check()) {
            return Ok(None);
        }
        let blocked_authors: BTreeSet<NodeId> = authors
            .into_iter()
            .filter(|author| blocked(author))
            .collect();
        let (current_members, revision) = {
            let known = self.known.lock().unwrap();
            match known.get(&group) {
                Some(known) => (known.members.clone(), known.revision),
                None => (BTreeSet::new(), 0),
            }
        };
        if revision != expected_revision {
            return Ok(None);
        }
        let witness_members = current_members.into_iter().filter(approved).collect();
        let clock = self.message_clock();
        let (membership_path, store_path, limits) = (
            self.directory.join(format!("{group}.json")),
            self.message_path(group),
            self.message_limits,
        );
        let note = self.admission.message_note(group);
        let boxes = Arc::clone(&self.message_outboxes);
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let _operation_guard = operation_guard;
            let _state_lock = state_lock;
            let file: GroupFile = storage::read_private_json(&membership_path, STATE_BYTES)?
                .context("this group has no membership file")?;
            let mut log = Group::load(Some(file), identity.id(), group)?;
            log.recompute(*group.as_bytes());
            let mut membership = Membership::new(group, &log);
            storage::private_directory(store_path.parent().unwrap_or(&store_path))?;
            let mut store = MessageStore::open(&store_path, identity.id(), group, limits)?;
            store.bind_outboxes(boxes)?;
            if let Some(note) = note {
                store.raise_seq_above(note);
            }
            let blocked = move |author: &NodeId| blocked_authors.contains(author);
            let mut env = Env {
                identity: &identity,
                membership: &mut membership,
                clock,
                blocked: &blocked,
                catchup: true,
                witness_members: Some(&witness_members),
            };
            Ok(Some(store.intake_sync_batch(
                &store_path,
                &mut env,
                &inputs,
            )?))
        })
        .await?
    }

    /// Serve requested fingerprints after the requester's eligibility was checked. Returns `None`
    /// when the membership revision changed since the snapshot (discard and retry); otherwise one
    /// offer per requested fingerprint in request order. An id not in `allowed` is unavailable.
    pub(crate) async fn message_catchup_serve(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        requested: Vec<MessageFingerprint>,
        allowed: BTreeSet<MessageFingerprint>,
        expected_revision: u64,
    ) -> Result<Option<Vec<ServedCatchup>>> {
        ensure!(
            !self.public_relay,
            "{}; this node cannot keep personal groups while public_relay is on",
            crate::node::PUBLIC_RELAY_DEDICATED_ONLY
        );
        let operation_guard = self.operations.clone().read_owned().await;
        let state_lock = self.state_lock.upgrade().context("node is stopping")?;
        ensure!(self.held.lock().unwrap().contains(&group), "unknown group");
        let guard = self.group_lock(group).lock_owned().await;
        let revision = self
            .known
            .lock()
            .unwrap()
            .get(&group)
            .map_or(0, |known| known.revision);
        if revision != expected_revision {
            return Ok(None);
        }
        let store_path = self.message_path(group);
        let limits = self.message_limits;
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let _operation_guard = operation_guard;
            let _state_lock = state_lock;
            let store = MessageStore::open(&store_path, identity.id(), group, limits)?;
            let mut out = Vec::with_capacity(requested.len());
            for fingerprint in requested {
                if !allowed.contains(&fingerprint) {
                    out.push(ServedCatchup::Unavailable);
                } else {
                    out.push(store.catchup_serve(&identity, &fingerprint)?);
                }
            }
            Ok(Some(out))
        })
        .await?
    }

    /// Recheck that every offered item a catch-up reply carries is still exactly what this node
    /// serves for its fingerprint (nothing newly retracted, pruned or replaced), under the group
    /// lock so the check is ordered with store and membership changes.
    pub(crate) async fn message_catchup_reply_valid(
        &self,
        identity: Arc<Identity>,
        group: NodeId,
        expected: Vec<(MessageFingerprint, ServedCatchup)>,
    ) -> Result<bool> {
        ensure!(
            !self.public_relay,
            "{}; this node cannot keep personal groups while public_relay is on",
            crate::node::PUBLIC_RELAY_DEDICATED_ONLY
        );
        let operation_guard = self.operations.clone().read_owned().await;
        let state_lock = self.state_lock.upgrade().context("node is stopping")?;
        ensure!(self.held.lock().unwrap().contains(&group), "unknown group");
        let guard = self.group_lock(group).lock_owned().await;
        let store_path = self.message_path(group);
        let limits = self.message_limits;
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let _operation_guard = operation_guard;
            let _state_lock = state_lock;
            let store = MessageStore::open(&store_path, identity.id(), group, limits)?;
            for (fingerprint, offer) in &expected {
                if store.catchup_serve(&identity, fingerprint)? != *offer {
                    return Ok(false);
                }
            }
            Ok(true)
        })
        .await?
    }

    /// The other members of `group` at the node's current view, split into the pinned contacts
    /// that get a delivery row and the members that are skipped with a reason (a group-only
    /// member needs a scoped session, step 3b; a pinned contact whose replacement key is
    /// pending or rejected gets no copy). A member who is not a pinned contact is a recipient only
    /// when `group_only` is `Ok` (Protected Links and forward secrecy are both on); otherwise it is
    /// skipped with that reason. `None` when the owner is not a current member or the
    /// group is unknown. Blocked members are included: the blocker's own copies still go to them
    /// (D-6, D-42). Memory only: no file or store lock is taken.
    pub(crate) fn send_snapshot(
        &self,
        group: NodeId,
        owner: NodeId,
        contacts: &HashMap<NodeId, PublicKey>,
        group_only: Result<(), message_outbox::Skip>,
    ) -> Option<(Vec<NodeId>, Vec<message_outbox::Skipped>)> {
        let decisions = self.admission.all_decisions();
        let known = self.known.lock().unwrap();
        let known = known.get(&group)?;
        if !known.members.contains(&owner) {
            return None;
        }
        let mut recipients = Vec::new();
        let mut skipped = Vec::new();
        for (peer, introduction) in &known.peers {
            if *peer == owner || !known.members.contains(peer) {
                continue;
            }
            // Report an unapproved key even when this group-only path would
            // also be unavailable. Never expose the owner's decision itself.
            if !keys::allows_replacement(group, *peer, Some(introduction), &decisions, contacts) {
                skipped.push(message_outbox::Skipped {
                    recipient: *peer,
                    reason: message_outbox::Skip::KeyNotApproved,
                });
            } else if !contacts.contains_key(peer)
                && let Err(reason) = group_only
            {
                // A group-only member needs Protected Links and forward secrecy (the scoped
                // ratchet): without them its copy could only travel in the clear, which is never
                // allowed, so it is skipped now with the reason.
                skipped.push(message_outbox::Skipped {
                    recipient: *peer,
                    reason,
                });
            } else {
                recipients.push(*peer);
            }
        }
        Some((recipients, skipped))
    }

    /// Is `peer` a current accepted member of `group` while the owner is one too? Memory only.
    pub(crate) fn is_current_member(&self, group: NodeId, owner: NodeId, peer: NodeId) -> bool {
        self.known
            .lock()
            .unwrap()
            .get(&group)
            .is_some_and(|known| known.members.contains(&owner) && known.members.contains(&peer))
    }

    /// Do the owner and `peer` share a group where both are current members? Memory only. A
    /// blocked contact's capability probe is answered only then (otherwise the answer would tell a
    /// blocked contact that this node is up, with no group between them).
    pub(crate) fn shares_group(&self, owner: NodeId, peer: NodeId) -> bool {
        self.known
            .lock()
            .unwrap()
            .values()
            .any(|known| known.members.contains(&owner) && known.members.contains(&peer))
    }

    /// May the owner write a group message copy to the pinned contact `peer` in `group` right
    /// now? Both are current members and the peer's introduction passes the key decision. The
    /// block list is NOT asked: a blocker's own copies still go to a blocked contact (D-42).
    pub(crate) fn may_copy(
        &self,
        group: NodeId,
        owner: NodeId,
        peer: NodeId,
        contacts: &HashMap<NodeId, PublicKey>,
    ) -> bool {
        if !contacts.contains_key(&peer) || !self.is_current_member(group, owner, peer) {
            return false;
        }
        self.allows_replacement(group, peer, contacts)
    }

    /// Tests only: use smaller limits.
    #[cfg(test)]
    pub(crate) fn set_message_limits(&mut self, limits: messages::Limits) {
        self.message_limits = limits;
    }
}
