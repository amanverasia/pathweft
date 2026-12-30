//! Ask to chat in the node (`docs/ask-to-chat-contract.md`, `docs/nearby-design.md` part D):
//! class-2 (`CLASS_ASK`) have/want/item/gone spreading over the same protected Nearby links
//! and low-priority lane, carrier and receiver rate limits, sealed save-before-receive
//! persistence, live contact pinning, day-key retention (`needed_day_keys`), and the owner
//! commands and events of the contract.
//!
//! Lock order: identical to `nearby.rs` — never hold the Nearby inner lock during disk I/O
//! or together with the discovery engine lock.

use super::nearby::{
    AskSnapshotOverride, BlockedAuthor, NearbyInner, NearbyRuntime, PlainState, WriterItem, err,
    nearby_name_fakes_signs,
};
use super::*;
use crate::NearbyAskAnswerKind;
use pathweft_core::ContactCard;
use pathweft_core::discovery::{Code, LinkId, Random, SodiumRandom};
use pathweft_core::nearby::{
    AuthorTag, DayIdentityManager, FUTURE_TOLERANCE_SECS, MESSAGE_LIFETIME_SECS, MessageId,
    NearbyMessage, RULES_VERSION, author_signs, next_local_4am,
};
use pathweft_core::nearby_ask::{
    AskAction, AskError, AskRow, AskState, AskWire, CarrierLimiter, PAIR_MEMORY_SECS,
    REQUEST_LIFETIME_SECS, REQUEST_NUMBER_BYTES, RowDirection, RowState, ask_id_from_wire,
};
use pathweft_core::spread::{
    CLASS_ASK, Clock, HaveEntry, LinkMedium, MAX_GONE_IDS, MAX_HAVE_ITEMS, MAX_HOPS,
    MAX_RECEIVED_HOPS, MAX_WANT_IDS, NeighbourKey, PRIVATE_DEFER_MS, PRIVATE_TRICKLE_MS,
    RANDOM_EIGHT_DAY_MS, SpreadFrame,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Weak;
use zeroize::Zeroizing;

/// Bounded class-2 carrier store: own steps are never evicted by strangers' items.
pub(super) const MAX_HELD_ASK_ITEMS: usize = 64;
const ASK_SEEN_CAPACITY: usize = 2_048;
const MAX_ASK_OFFERS_PER_NEIGHBOUR: usize = 64;
const MAX_ASK_OUTSTANDING_BLE: usize = 2;
const MAX_ASK_OUTSTANDING_WIFI: usize = 4;
const MAX_ASK_LATE_WANTS: usize = 32;
const MAX_ASK_PEER_KNOWS: usize = 256;
const MAX_PEER_DAY_ENDS: usize = 1_000;

const ASK_HAVE_BATCH_MS: u64 = 250;
const ASK_HAVE_REPEAT_MS: u64 = 30_000;
const ASK_HAVE_REPEAT_MAX_MS: u64 = 300_000;
const ASK_WANT_TIMEOUT_MS: u64 = 5_000;
const ASK_LATE_ACCEPT_MS: u64 = 300_000;
const ASK_RETRY_PAUSE_MS: u64 = 30_000;
const ASK_MAX_RETRY_PAUSE_MS: u64 = 120_000;
const ASK_MAX_WANT_ATTEMPTS: usize = 5;
const ASK_MAX_BODY_SENDS: usize = 4;
const ASK_BODY_SEND_FORGET_MS: u64 = 600_000;
const ASK_BAD_ITEM_LIMIT: usize = 10;
const ASK_BAD_ITEM_WINDOW_MS: u64 = 600_000;
const ASK_BAD_PEER_MUTE_MS: u64 = 600_000;
const ASK_REMEMBER_NEIGHBOUR_MS: u64 = 600_000;
const ASK_MAX_REMEMBERED_NEIGHBOURS: usize = 256;

const ASK_NEIGHBOUR_FRAME_BURST: u64 = 120;
const ASK_NEIGHBOUR_FRAME_PER_MIN: u64 = 120;
const ASK_NEIGHBOUR_OFFER_BURST: u64 = 120;
const ASK_NEIGHBOUR_OFFER_PER_MIN: u64 = 60;
const ASK_NEIGHBOUR_GIVE_BURST: u64 = 60;
const ASK_NEIGHBOUR_GIVE_PER_MIN: u64 = 30;
const MS_PER_MIN: u64 = 60_000;
const RANDOM_EIGHT_DIVISOR: u8 = 4;

/// Bounded queue into the single serialized save-before-receive commit worker.
pub(super) const ASK_COMMIT_QUEUE_CAP: usize = 32;
/// Retry interval for retryable core outcomes (`DeviceRateLimited`, `MissingDayIdentity`, `Full`).
const ASK_RETRY_SPACING_MS: u64 = 2_000;
const MAX_UNOFFERED: usize = 32;
/// A block may make room in a full list only when its author was not heard from for longer.
pub(super) const QUIET_BEFORE_ROOM_SECS: u64 = 30 * 3600;
/// Hard ceiling on stranger-triggered disk writes per minute (matches the device step cap).
const STRANGER_WRITE_MAX_PER_MIN: usize = 10;
/// Minimum spacing between re-offers triggered by repeated step-2 (`Yes`) arrivals for one ID.
const REPEAT_DONE_SPACING_MS: u64 = 5_000;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PlainPeerDayEnd {
    pub(super) author: String,
    pub(super) day_end_secs: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PlainAskCarried {
    #[serde(with = "storage::base64_bytes")]
    pub(super) wire: Vec<u8>,
    pub(super) hops: u8,
    pub(super) age_secs: u16,
    pub(super) own: bool,
    pub(super) delivered: bool,
}

pub(super) struct AskCommitItem {
    pub(super) id: MessageId,
    pub(super) wire: Vec<u8>,
}

// ---- Exact integer token bucket (same units as spread.rs) --------------------------------

#[derive(Clone, Debug)]
struct AskBucket {
    units: u64,
    at_ms: u64,
}

impl AskBucket {
    fn new_full(now_ms: u64, burst: u64) -> Self {
        Self {
            units: burst.saturating_mul(MS_PER_MIN),
            at_ms: now_ms,
        }
    }

    fn take(&mut self, now_ms: u64, rate_per_min: u64, burst: u64) -> bool {
        let elapsed = now_ms.saturating_sub(self.at_ms);
        self.at_ms = self.at_ms.max(now_ms);
        let cap = burst.saturating_mul(MS_PER_MIN);
        self.units = self
            .units
            .saturating_add(elapsed.saturating_mul(rate_per_min))
            .min(cap);
        if self.units >= MS_PER_MIN {
            self.units -= MS_PER_MIN;
            true
        } else {
            false
        }
    }
}

struct AskSeenSet {
    capacity: usize,
    order: VecDeque<MessageId>,
    set: HashSet<MessageId>,
}

impl AskSeenSet {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            order: VecDeque::new(),
            set: HashSet::new(),
        }
    }

    fn contains(&self, id: &MessageId) -> bool {
        self.set.contains(id)
    }

    fn insert(&mut self, id: MessageId) {
        if self.set.contains(&id) {
            return;
        }
        if self.order.len() >= self.capacity
            && let Some(old) = self.order.pop_front()
        {
            self.set.remove(&old);
        }
        self.order.push_back(id);
        self.set.insert(id);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.set.len()
    }
}

struct HeldAskItem {
    wire: AskWire,
    hops: u8,
    age_base_ms: u64,
    arrived_mono_ms: u64,
    own: bool,
    delivered_to_ask: bool,
    retry_pending: bool,
    retry_after_ms: u64,
}

impl HeldAskItem {
    fn age_ms(&self, mono_ms: u64) -> u64 {
        self.age_base_ms
            .saturating_add(mono_ms.saturating_sub(self.arrived_mono_ms))
    }

    fn age_secs(&self, mono_ms: u64) -> u16 {
        (self.age_ms(mono_ms) / 1000).min(u64::from(u16::MAX)) as u16
    }

    fn is_expired(&self, clock: Clock) -> bool {
        if self.age_ms(clock.mono_ms) >= REQUEST_LIFETIME_SECS * 1000 {
            return true;
        }
        clock.wall_secs.is_some_and(|now| {
            now >= u64::from(self.wire.sent_secs()).saturating_add(REQUEST_LIFETIME_SECS)
        })
    }

    fn offerable(&self, clock: Clock) -> bool {
        self.hops >= 1 && !self.is_expired(clock)
    }
}

#[derive(Clone, Copy)]
struct AskOffer {
    author_tag: AuthorTag,
    hops_left: u8,
    age_secs: u16,
    received_mono_ms: u64,
}

#[derive(Clone, Copy)]
struct AskOutstanding {
    author_tag: AuthorTag,
    hops_left: u8,
    sent_mono_ms: u64,
}

#[derive(Clone, Copy)]
struct AskLateWant {
    id: MessageId,
    author_tag: AuthorTag,
    hops_left: u8,
    expired_mono_ms: u64,
}

struct AskNeighbourKeyState {
    frames_in: AskBucket,
    offers_in: AskBucket,
    give_out: AskBucket,
    bad_items: VecDeque<u64>,
    muted_until_ms: Option<u64>,
    unanswered: HashMap<MessageId, (usize, u64)>,
    body_sends: HashMap<MessageId, (usize, u64)>,
    last_down_ms: Option<u64>,
    live_links: usize,
}

impl AskNeighbourKeyState {
    fn new(now_ms: u64) -> Self {
        Self {
            frames_in: AskBucket::new_full(now_ms, ASK_NEIGHBOUR_FRAME_BURST),
            offers_in: AskBucket::new_full(now_ms, ASK_NEIGHBOUR_OFFER_BURST),
            give_out: AskBucket::new_full(now_ms, ASK_NEIGHBOUR_GIVE_BURST),
            bad_items: VecDeque::new(),
            muted_until_ms: None,
            unanswered: HashMap::new(),
            body_sends: HashMap::new(),
            last_down_ms: None,
            live_links: 0,
        }
    }

    fn is_muted(&self, now_ms: u64) -> bool {
        self.muted_until_ms.is_some_and(|until| now_ms < until)
    }

    fn record_bad_item(&mut self, now_ms: u64) {
        while self
            .bad_items
            .front()
            .is_some_and(|t| now_ms.saturating_sub(*t) >= ASK_BAD_ITEM_WINDOW_MS)
        {
            self.bad_items.pop_front();
        }
        self.bad_items.push_back(now_ms);
        if self.bad_items.len() >= ASK_BAD_ITEM_LIMIT {
            self.muted_until_ms = Some(now_ms.saturating_add(ASK_BAD_PEER_MUTE_MS));
            self.bad_items.clear();
        }
    }

    fn record_unanswered(&mut self, id: MessageId, now_ms: u64, disconnect: bool) {
        if !self.unanswered.contains_key(&id)
            && self.unanswered.len() >= MAX_ASK_OFFERS_PER_NEIGHBOUR
            && let Some(oldest) = self
                .unanswered
                .iter()
                .min_by_key(|(_, (_, until))| *until)
                .map(|(k, _)| *k)
        {
            self.unanswered.remove(&oldest);
        }
        let entry = self.unanswered.entry(id).or_insert((0, 0));
        entry.0 = entry.0.saturating_add(1);
        let pause = match entry.0 {
            1 if disconnect => 0,
            1 => ASK_RETRY_PAUSE_MS,
            2 => ASK_RETRY_PAUSE_MS * 2,
            _ => ASK_MAX_RETRY_PAUSE_MS,
        };
        entry.1 = now_ms.saturating_add(pause);
    }

    fn may_want(&mut self, id: &MessageId, now_ms: u64) -> bool {
        let Some(&(attempts, next_at)) = self.unanswered.get(id) else {
            return true;
        };
        if now_ms < next_at {
            return false;
        }
        if attempts >= ASK_MAX_WANT_ATTEMPTS {
            self.unanswered.remove(id);
            return false;
        }
        true
    }

    fn record_body_send(&mut self, id: MessageId, now_ms: u64) -> bool {
        if let Some(&(count, last)) = self.body_sends.get(&id) {
            if now_ms.saturating_sub(last) >= ASK_BODY_SEND_FORGET_MS {
                self.body_sends.insert(id, (1, now_ms));
                return true;
            }
            if count >= ASK_MAX_BODY_SENDS || now_ms.saturating_sub(last) < ASK_WANT_TIMEOUT_MS {
                return false;
            }
            self.body_sends.insert(id, (count + 1, now_ms));
            return true;
        }
        if self.body_sends.len() >= MAX_ASK_OFFERS_PER_NEIGHBOUR
            && let Some(oldest) = self
                .body_sends
                .iter()
                .min_by_key(|(_, (_, last))| *last)
                .map(|(k, _)| *k)
        {
            self.body_sends.remove(&oldest);
        }
        self.body_sends.insert(id, (1, now_ms));
        true
    }
}

struct AskLinkState {
    neighbour: NeighbourKey,
    medium: LinkMedium,
    own_code: Code,
    peer_code: Code,
    peer_has: HashSet<MessageId>,
    peer_knows: HashMap<MessageId, u8>,
    offers: HashMap<MessageId, AskOffer>,
    outstanding: HashMap<MessageId, AskOutstanding>,
    late_wants: VecDeque<AskLateWant>,
    pending_have: VecDeque<MessageId>,
    pending_have_since_ms: Option<u64>,
    pending_gone: VecDeque<MessageId>,
    private_defer_until_ms: u64,
    last_trickle_ms: u64,
    next_repeat_ms: u64,
    repeat_interval_ms: u64,
    got_want_since_repeat: bool,
}

impl AskLinkState {
    fn new(
        neighbour: NeighbourKey,
        medium: LinkMedium,
        own_code: Code,
        peer_code: Code,
        now_ms: u64,
    ) -> Self {
        Self {
            neighbour,
            medium,
            own_code,
            peer_code,
            peer_has: HashSet::new(),
            peer_knows: HashMap::new(),
            offers: HashMap::new(),
            outstanding: HashMap::new(),
            late_wants: VecDeque::new(),
            pending_have: VecDeque::new(),
            pending_have_since_ms: None,
            pending_gone: VecDeque::new(),
            private_defer_until_ms: 0,
            last_trickle_ms: 0,
            next_repeat_ms: now_ms.saturating_add(ASK_HAVE_REPEAT_MS),
            repeat_interval_ms: ASK_HAVE_REPEAT_MS,
            got_want_since_repeat: false,
        }
    }

    fn max_outstanding(&self) -> usize {
        match self.medium {
            LinkMedium::Ble => MAX_ASK_OUTSTANDING_BLE,
            LinkMedium::Wifi => MAX_ASK_OUTSTANDING_WIFI,
        }
    }

    fn raise_peer_knows(&mut self, id: MessageId, hops: u8) {
        if !self.peer_knows.contains_key(&id)
            && self.peer_knows.len() >= MAX_ASK_PEER_KNOWS
            && let Some(any) = self.peer_knows.keys().next().copied()
        {
            self.peer_knows.remove(&any);
        }
        let slot = self.peer_knows.entry(id).or_insert(0);
        *slot = (*slot).max(hops);
    }

    fn note_peer_has(&mut self, id: MessageId) {
        if !self.peer_has.contains(&id)
            && self.peer_has.len() >= MAX_ASK_PEER_KNOWS
            && let Some(any) = self.peer_has.iter().next().copied()
        {
            self.peer_has.remove(&any);
        }
        self.peer_has.insert(id);
    }

    fn queue_have(&mut self, id: MessageId, now_ms: u64) {
        if self.pending_have.contains(&id) {
            return;
        }
        if self.pending_have.len() >= MAX_HAVE_ITEMS {
            self.pending_have.pop_front();
        }
        if self.pending_have_since_ms.is_none() {
            self.pending_have_since_ms = Some(now_ms);
        }
        self.pending_have.push_back(id);
    }

    fn queue_gone(&mut self, id: MessageId) {
        if !self.pending_gone.contains(&id) && self.pending_gone.len() < MAX_GONE_IDS {
            self.pending_gone.push_back(id);
        }
    }
}

/// Pure, bounded class-2 (`CLASS_ASK`) spreading machine.
pub(super) struct AskSpreader {
    eight_secret: [u8; 16],
    held: HashMap<MessageId, HeldAskItem>,
    seen: AskSeenSet,
    limiter: CarrierLimiter,
    links: HashMap<LinkId, AskLinkState>,
    keys: HashMap<NeighbourKey, AskNeighbourKeyState>,
    repeat_done_at: HashMap<MessageId, u64>,
}

pub(super) struct AskSpreadResult {
    pub(super) sends: Vec<(LinkId, SpreadFrame)>,
    pub(super) to_commit: Vec<AskCommitItem>,
}

impl AskSpreadResult {
    fn empty() -> Self {
        Self {
            sends: Vec::new(),
            to_commit: Vec::new(),
        }
    }
}

impl AskSpreader {
    pub(super) fn new(now_secs: u64) -> Self {
        let mut eight_secret = [0_u8; 16];
        SodiumRandom.fill(&mut eight_secret);
        Self {
            eight_secret,
            held: HashMap::new(),
            seen: AskSeenSet::new(ASK_SEEN_CAPACITY),
            limiter: CarrierLimiter::new(now_secs),
            links: HashMap::new(),
            keys: HashMap::new(),
            repeat_done_at: HashMap::new(),
        }
    }

    fn received_hops(&self, neighbour: NeighbourKey, mono_ms: u64, offered: u8) -> u8 {
        if offered == 0 {
            return 0;
        }
        if offered >= MAX_HOPS {
            let day = mono_ms / RANDOM_EIGHT_DAY_MS;
            let digest = Sha256::new()
                .chain_update(b"pathweft/nearby-ask-eight/v1\0")
                .chain_update(self.eight_secret)
                .chain_update(neighbour.0)
                .chain_update(day.to_be_bytes())
                .finalize();
            if digest[0] % RANDOM_EIGHT_DIVISOR == 0 {
                return MAX_HOPS;
            }
            return MAX_RECEIVED_HOPS;
        }
        offered.saturating_sub(1).min(MAX_RECEIVED_HOPS)
    }

    fn key_state(&mut self, key: NeighbourKey, now_ms: u64) -> &mut AskNeighbourKeyState {
        if !self.keys.contains_key(&key)
            && self.keys.len() >= ASK_MAX_REMEMBERED_NEIGHBOURS
            && let Some(evict) = self
                .keys
                .iter()
                .filter(|(_, s)| s.live_links == 0)
                .min_by_key(|(_, s)| s.last_down_ms.unwrap_or(0))
                .map(|(k, _)| *k)
        {
            self.keys.remove(&evict);
        }
        self.keys
            .entry(key)
            .or_insert_with(|| AskNeighbourKeyState::new(now_ms))
    }

    pub(super) fn note_delivered(&mut self, id: &MessageId) {
        if let Some(item) = self.held.get_mut(id) {
            item.delivered_to_ask = true;
            item.retry_pending = false;
        }
    }

    pub(super) fn is_delivered(&self, id: &MessageId) -> bool {
        self.held.get(id).is_some_and(|item| item.delivered_to_ask)
    }

    pub(super) fn note_retryable(&mut self, id: &MessageId, retry_after_ms: u64) {
        if let Some(item) = self.held.get_mut(id) {
            item.retry_pending = true;
            item.retry_after_ms = retry_after_ms;
        }
    }

    /// Wake every retry-pending item immediately (e.g. after `nearby_ask_saved` or clock restore).
    pub(super) fn wake_retries(&mut self) {
        for item in self.held.values_mut() {
            if item.retry_pending {
                item.retry_after_ms = 0;
            }
        }
    }

    pub(super) fn due_retries(&mut self, mono_ms: u64) -> Vec<AskCommitItem> {
        let mut out = Vec::new();
        for (id, item) in &mut self.held {
            if item.retry_pending && !item.delivered_to_ask && mono_ms >= item.retry_after_ms {
                item.retry_after_ms = mono_ms.saturating_add(ASK_RETRY_SPACING_MS);
                out.push(AskCommitItem {
                    id: *id,
                    wire: item.wire.wire_bytes().to_vec(),
                });
                if out.len() >= ASK_COMMIT_QUEUE_CAP {
                    break;
                }
            }
        }
        out
    }

    /// Insert one of our own sealed steps (step 1, step 2, or step 3) and immediately offer
    /// it to every up neighbour that hasn't shown it already holds it.
    pub(super) fn insert_own(
        &mut self,
        wire_bytes: &[u8],
        clock: Clock,
        force_reoffer: bool,
    ) -> Vec<(LinkId, SpreadFrame)> {
        let Ok(wire) = AskWire::decode_verified(wire_bytes) else {
            return Vec::new();
        };
        let id = wire.spread_id();
        let age_secs = clock
            .wall_secs
            .map(|now| now.saturating_sub(u64::from(wire.sent_secs())))
            .unwrap_or(0);
        if age_secs >= REQUEST_LIFETIME_SECS {
            return Vec::new();
        }
        if !self.held.contains_key(&id) {
            self.make_room_for_own();
            self.held.insert(
                id,
                HeldAskItem {
                    wire,
                    hops: MAX_HOPS,
                    age_base_ms: age_secs.saturating_mul(1000),
                    arrived_mono_ms: clock.mono_ms,
                    own: true,
                    delivered_to_ask: true,
                    retry_pending: false,
                    retry_after_ms: 0,
                },
            );
        }
        self.seen.insert(id);
        let mut sends = Vec::new();
        let mut link_ids: Vec<LinkId> = self.links.keys().copied().collect();
        link_ids.sort_by_key(|l| l.0);
        for link in link_ids {
            if force_reoffer && let Some(nb) = self.links.get_mut(&link) {
                nb.peer_knows.remove(&id);
                nb.peer_has.remove(&id);
            }
            if let Some(frame) = self.build_single_have(link, id, clock) {
                sends.push((link, frame));
            }
        }
        sends
    }

    /// Re-offer an existing held step (e.g. a repeated `Yes` triggering a resend of `Done`),
    /// rate-limited so repeated `Yes` frames cannot cause a `Have` storm.
    pub(super) fn reoffer_own_rate_limited(
        &mut self,
        wire_bytes: &[u8],
        clock: Clock,
    ) -> Vec<(LinkId, SpreadFrame)> {
        let Some(id) = ask_id_from_wire(wire_bytes) else {
            return Vec::new();
        };
        if let Some(&last) = self.repeat_done_at.get(&id)
            && clock.mono_ms.saturating_sub(last) < REPEAT_DONE_SPACING_MS
        {
            return Vec::new();
        }
        self.repeat_done_at.insert(id, clock.mono_ms);
        self.insert_own(wire_bytes, clock, true)
    }

    pub(super) fn retain_own_ids(&mut self, active_own: &HashSet<MessageId>) {
        self.held
            .retain(|id, item| !item.own || active_own.contains(id));
    }

    fn make_room_for_own(&mut self) {
        if self.held.len() < MAX_HELD_ASK_ITEMS {
            return;
        }
        if let Some(evict) = self
            .held
            .iter()
            .filter(|(_, item)| !item.own)
            .min_by_key(|(_, item)| item.arrived_mono_ms)
            .map(|(id, _)| *id)
        {
            self.held.remove(&evict);
        }
    }

    fn make_room_for_carried(&mut self) -> bool {
        if self.held.len() < MAX_HELD_ASK_ITEMS {
            return true;
        }
        if let Some(evict) = self
            .held
            .iter()
            .filter(|(_, item)| !item.own && !item.retry_pending)
            .min_by_key(|(_, item)| item.arrived_mono_ms)
            .map(|(id, _)| *id)
        {
            self.held.remove(&evict);
            return true;
        }
        false
    }

    fn build_single_have(
        &mut self,
        link: LinkId,
        id: MessageId,
        clock: Clock,
    ) -> Option<SpreadFrame> {
        let held = self.held.get(&id)?;
        if !held.offerable(clock) {
            return None;
        }
        let nb = self.links.get_mut(&link)?;
        if nb.peer_has.contains(&id) || nb.peer_knows.get(&id).copied().unwrap_or(0) >= held.hops {
            return None;
        }
        let entry = held
            .wire
            .have_entry(held.hops, held.age_secs(clock.mono_ms));
        nb.raise_peer_knows(id, held.hops);
        nb.repeat_interval_ms = ASK_HAVE_REPEAT_MS;
        Some(SpreadFrame::Have {
            sender: nb.own_code,
            class: CLASS_ASK,
            entries: vec![entry],
        })
    }

    fn build_full_have(&mut self, link: LinkId, clock: Clock) -> Vec<SpreadFrame> {
        let Some(nb) = self.links.get_mut(&link) else {
            return Vec::new();
        };
        let mut items: Vec<(MessageId, HaveEntry)> = self
            .held
            .iter()
            .filter(|(id, item)| {
                item.offerable(clock)
                    && !nb.peer_has.contains(id)
                    && nb.peer_knows.get(id).copied().unwrap_or(0) < item.hops
            })
            .map(|(id, item)| {
                (
                    *id,
                    item.wire
                        .have_entry(item.hops, item.age_secs(clock.mono_ms)),
                )
            })
            .collect();
        items.sort_by_key(|(_, e)| e.age_secs);
        let mut frames = Vec::new();
        for chunk in items.chunks(MAX_HAVE_ITEMS) {
            let mut entries = Vec::with_capacity(chunk.len());
            for (id, entry) in chunk {
                nb.raise_peer_knows(*id, entry.hops_left);
                entries.push(*entry);
            }
            frames.push(SpreadFrame::Have {
                sender: nb.own_code,
                class: CLASS_ASK,
                entries,
            });
        }
        frames
    }

    pub(super) fn neighbour_up(
        &mut self,
        clock: Clock,
        link: LinkId,
        neighbour: NeighbourKey,
        medium: LinkMedium,
        own_code: Code,
        peer_code: Code,
    ) -> Vec<(LinkId, SpreadFrame)> {
        if let Some(old) = self.links.remove(&link)
            && let Some(ks) = self.keys.get_mut(&old.neighbour)
        {
            ks.live_links = ks.live_links.saturating_sub(1);
        }
        {
            let ks = self.key_state(neighbour, clock.mono_ms);
            ks.live_links = ks.live_links.saturating_add(1);
            ks.last_down_ms = None;
        }
        self.links.insert(
            link,
            AskLinkState::new(neighbour, medium, own_code, peer_code, clock.mono_ms),
        );
        self.build_full_have(link, clock)
            .into_iter()
            .map(|f| (link, f))
            .collect()
    }

    pub(super) fn neighbour_down(&mut self, link: LinkId, mono_ms: u64) {
        let Some(nb) = self.links.remove(&link) else {
            return;
        };
        if let Some(ks) = self.keys.get_mut(&nb.neighbour) {
            ks.live_links = ks.live_links.saturating_sub(1);
            if ks.live_links == 0 {
                ks.last_down_ms = Some(mono_ms);
            }
            for id in nb.outstanding.keys() {
                ks.record_unanswered(*id, mono_ms, true);
            }
        }
    }

    pub(super) fn private_activity(&mut self, link: LinkId, mono_ms: u64) {
        if let Some(nb) = self.links.get_mut(&link) {
            nb.private_defer_until_ms = mono_ms.saturating_add(PRIVATE_DEFER_MS);
        }
    }

    pub(super) fn handle_frame(
        &mut self,
        clock: Clock,
        link: LinkId,
        frame: SpreadFrame,
        seen_today: &dyn Fn(&PublicKey) -> bool,
    ) -> AskSpreadResult {
        let mut out = AskSpreadResult::empty();
        let Some(neighbour) = self
            .links
            .get(&link)
            .and_then(|nb| (nb.peer_code == frame.sender_code()).then_some(nb.neighbour))
        else {
            return out;
        };
        if let Some(ks) = self.keys.get(&neighbour)
            && ks.is_muted(clock.mono_ms)
        {
            return out;
        }
        if !matches!(frame, SpreadFrame::Item { .. }) {
            let allowed = self.key_state(neighbour, clock.mono_ms).frames_in.take(
                clock.mono_ms,
                ASK_NEIGHBOUR_FRAME_PER_MIN,
                ASK_NEIGHBOUR_FRAME_BURST,
            );
            if !allowed {
                return out;
            }
        }
        match frame {
            SpreadFrame::Have {
                class: CLASS_ASK,
                entries,
                ..
            } => {
                self.handle_have(clock, link, neighbour, entries);
            }
            SpreadFrame::Want {
                class: CLASS_ASK,
                ids,
                ..
            } => {
                self.handle_want(clock, link, neighbour, ids, &mut out);
            }
            SpreadFrame::Item {
                class: CLASS_ASK,
                hops_left,
                age_secs,
                bytes,
                ..
            } => {
                self.handle_item(
                    clock, link, neighbour, hops_left, age_secs, bytes, seen_today, &mut out,
                );
            }
            SpreadFrame::Gone { ids, .. } => {
                self.handle_gone(clock, link, neighbour, ids);
            }
            _ => {}
        }
        self.flush_link_wants(clock, link, &mut out.sends);
        out
    }

    fn handle_have(
        &mut self,
        clock: Clock,
        link: LinkId,
        neighbour: NeighbourKey,
        entries: Vec<HaveEntry>,
    ) {
        let mut raised_ids: Vec<MessageId> = Vec::new();
        for entry in entries {
            {
                let Some(nb) = self.links.get_mut(&link) else {
                    return;
                };
                nb.raise_peer_knows(entry.id, entry.hops_left);
                nb.note_peer_has(entry.id);
            }
            if u64::from(entry.age_secs) >= REQUEST_LIFETIME_SECS {
                continue;
            }
            let keep_hops = self.received_hops(neighbour, clock.mono_ms, entry.hops_left);
            if let Some(held) = self.held.get_mut(&entry.id) {
                if keep_hops > held.hops {
                    held.hops = keep_hops;
                    raised_ids.push(entry.id);
                }
                continue;
            }
            if self.seen.contains(&entry.id) {
                continue;
            }
            let offer_ok = self.key_state(neighbour, clock.mono_ms).offers_in.take(
                clock.mono_ms,
                ASK_NEIGHBOUR_OFFER_PER_MIN,
                ASK_NEIGHBOUR_OFFER_BURST,
            );
            if !offer_ok {
                break;
            }
            if let Some(nb) = self.links.get_mut(&link) {
                if nb.outstanding.contains_key(&entry.id) {
                    continue;
                }
                if !nb.offers.contains_key(&entry.id)
                    && nb.offers.len() >= MAX_ASK_OFFERS_PER_NEIGHBOUR
                    && let Some(oldest) = nb
                        .offers
                        .iter()
                        .max_by_key(|(_, o)| o.age_secs)
                        .map(|(k, _)| *k)
                {
                    nb.offers.remove(&oldest);
                }
                nb.offers.insert(
                    entry.id,
                    AskOffer {
                        author_tag: entry.author_tag,
                        hops_left: entry.hops_left,
                        age_secs: entry.age_secs,
                        received_mono_ms: clock.mono_ms,
                    },
                );
            }
        }
        for id in raised_ids {
            self.queue_have_except(id, Some(link), clock.mono_ms);
        }
    }

    fn handle_want(
        &mut self,
        clock: Clock,
        link: LinkId,
        neighbour: NeighbourKey,
        ids: Vec<MessageId>,
        out: &mut AskSpreadResult,
    ) {
        let Some(own_code) = self.links.get_mut(&link).map(|nb| {
            nb.got_want_since_repeat = true;
            nb.repeat_interval_ms = ASK_HAVE_REPEAT_MS;
            nb.own_code
        }) else {
            return;
        };
        for id in ids {
            if !self.held.get(&id).is_some_and(|it| it.offerable(clock)) {
                if let Some(nb) = self.links.get_mut(&link) {
                    nb.queue_gone(id);
                }
                continue;
            }
            let give_ok = self.key_state(neighbour, clock.mono_ms).give_out.take(
                clock.mono_ms,
                ASK_NEIGHBOUR_GIVE_PER_MIN,
                ASK_NEIGHBOUR_GIVE_BURST,
            );
            if !give_ok {
                break;
            }
            if !self
                .key_state(neighbour, clock.mono_ms)
                .record_body_send(id, clock.mono_ms)
            {
                continue;
            }
            let item = self.held.get(&id).unwrap();
            let frame = SpreadFrame::Item {
                sender: own_code,
                class: CLASS_ASK,
                hops_left: item.hops,
                age_secs: item.age_secs(clock.mono_ms),
                bytes: item.wire.wire_bytes().to_vec(),
            };
            out.sends.push((link, frame));
        }
        if let Some(nb) = self.links.get_mut(&link)
            && !nb.pending_gone.is_empty()
        {
            let gone_ids: Vec<MessageId> = nb.pending_gone.drain(..).collect();
            out.sends.push((
                link,
                SpreadFrame::Gone {
                    sender: nb.own_code,
                    ids: gone_ids,
                },
            ));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_item(
        &mut self,
        clock: Clock,
        link: LinkId,
        neighbour: NeighbourKey,
        hops_left: u8,
        age_secs: u16,
        bytes: Vec<u8>,
        seen_today: &dyn Fn(&PublicKey) -> bool,
        out: &mut AskSpreadResult,
    ) {
        // Drop unsolicited items BEFORE verifying the Ed25519 signature (A4).
        let Some(id) = ask_id_from_wire(&bytes) else {
            self.key_state(neighbour, clock.mono_ms)
                .record_bad_item(clock.mono_ms);
            return;
        };
        let wanted = {
            let Some(nb) = self.links.get_mut(&link) else {
                return;
            };
            nb.offers.remove(&id);
            if let Some(os) = nb.outstanding.remove(&id) {
                Some((os.author_tag, os.hops_left))
            } else if let Some(pos) = nb.late_wants.iter().position(|w| {
                w.id == id && clock.mono_ms.saturating_sub(w.expired_mono_ms) < ASK_LATE_ACCEPT_MS
            }) {
                let late = nb.late_wants.remove(pos).unwrap();
                Some((late.author_tag, late.hops_left))
            } else {
                None
            }
        };
        let Some((expected_tag, offered_hops)) = wanted else {
            return;
        };
        let Ok(wire) = AskWire::decode_verified(&bytes) else {
            self.key_state(neighbour, clock.mono_ms)
                .record_bad_item(clock.mono_ms);
            return;
        };
        if wire.spread_id() != id || wire.author_tag() != expected_tag {
            self.key_state(neighbour, clock.mono_ms)
                .record_bad_item(clock.mono_ms);
            return;
        }
        if let Some(ks) = self.keys.get_mut(&neighbour) {
            ks.unanswered.remove(&id);
        }
        if u64::from(age_secs) >= REQUEST_LIFETIME_SECS {
            self.seen.insert(id);
            return;
        }
        if let Some(now) = clock.wall_secs {
            let sent = u64::from(wire.sent_secs());
            if sent > now.saturating_add(FUTURE_TOLERANCE_SECS) {
                return;
            }
            if now >= sent.saturating_add(REQUEST_LIFETIME_SECS) {
                self.seen.insert(id);
                return;
            }
        }
        let effective_hops = hops_left.min(offered_hops);
        let keep_hops = self.received_hops(neighbour, clock.mono_ms, effective_hops);
        if let Some(existing) = self.held.get_mut(&id) {
            if keep_hops > existing.hops {
                existing.hops = keep_hops;
                self.queue_have_except(id, Some(link), clock.mono_ms);
            }
            return;
        }
        if self.seen.contains(&id) {
            return;
        }
        let limiter_secs = clock.wall_secs.unwrap_or(clock.mono_ms / 1000);
        let is_seen = seen_today(&wire.author());
        if !self.limiter.allow(limiter_secs, &wire.author(), is_seen) {
            // Do NOT insert into `seen`: carrier budget refusal is temporary.
            return;
        }
        if !self.make_room_for_carried() {
            return;
        }
        self.held.insert(
            id,
            HeldAskItem {
                wire,
                hops: keep_hops,
                age_base_ms: u64::from(age_secs).saturating_mul(1000),
                arrived_mono_ms: clock.mono_ms,
                own: false,
                delivered_to_ask: false,
                retry_pending: false,
                retry_after_ms: 0,
            },
        );
        self.seen.insert(id);
        if keep_hops >= 1 {
            self.queue_have_except(id, Some(link), clock.mono_ms);
        }
        out.to_commit.push(AskCommitItem { id, wire: bytes });
    }

    fn handle_gone(
        &mut self,
        clock: Clock,
        link: LinkId,
        neighbour: NeighbourKey,
        ids: Vec<MessageId>,
    ) {
        let Some(nb) = self.links.get_mut(&link) else {
            return;
        };
        let mut failed = Vec::new();
        for id in ids {
            nb.offers.remove(&id);
            if nb.outstanding.remove(&id).is_some() {
                failed.push(id);
            }
        }
        for id in failed {
            self.key_state(neighbour, clock.mono_ms)
                .record_unanswered(id, clock.mono_ms, false);
        }
    }

    fn queue_have_except(&mut self, id: MessageId, skip: Option<LinkId>, mono_ms: u64) {
        for (&link, nb) in &mut self.links {
            if Some(link) == skip || nb.peer_has.contains(&id) {
                continue;
            }
            nb.queue_have(id, mono_ms);
        }
    }

    fn flush_link_wants(
        &mut self,
        clock: Clock,
        link: LinkId,
        sends: &mut Vec<(LinkId, SpreadFrame)>,
    ) {
        let Some(nb) = self.links.get(&link) else {
            return;
        };
        let neighbour = nb.neighbour;
        if self
            .keys
            .get(&neighbour)
            .is_some_and(|ks| ks.is_muted(clock.mono_ms))
        {
            return;
        }
        let max_out = nb.max_outstanding();
        let current_out = nb.outstanding.len();
        if current_out >= max_out || nb.offers.is_empty() {
            return;
        }
        let deferred = clock.mono_ms < nb.private_defer_until_ms;
        let trickle_ready = clock.mono_ms.saturating_sub(nb.last_trickle_ms) >= PRIVATE_TRICKLE_MS;
        if deferred && !trickle_ready {
            return;
        }
        let want_cap = if deferred {
            1
        } else {
            (max_out - current_out).min(MAX_WANT_IDS)
        };
        let mut candidates: Vec<(MessageId, AskOffer)> = nb
            .offers
            .iter()
            .filter(|(id, o)| {
                !self.held.contains_key(id)
                    && !self.seen.contains(id)
                    && !nb.outstanding.contains_key(id)
                    && u64::from(o.age_secs)
                        .saturating_add(clock.mono_ms.saturating_sub(o.received_mono_ms) / 1000)
                        < REQUEST_LIFETIME_SECS
            })
            .map(|(id, o)| (*id, *o))
            .collect();
        // Newest offers first.
        candidates.sort_by_key(|(id, o)| (o.age_secs, *id));

        let mut chosen = Vec::new();
        for (id, offer) in candidates {
            if chosen.len() >= want_cap {
                break;
            }
            let already_asked_elsewhere = self
                .links
                .iter()
                .any(|(&l, other)| l != link && other.outstanding.contains_key(&id));
            if already_asked_elsewhere {
                continue;
            }
            if !self
                .key_state(neighbour, clock.mono_ms)
                .may_want(&id, clock.mono_ms)
            {
                continue;
            }
            chosen.push((id, offer));
        }
        if chosen.is_empty() {
            return;
        }
        let Some(nb) = self.links.get_mut(&link) else {
            return;
        };
        if deferred {
            nb.last_trickle_ms = clock.mono_ms;
        }
        let mut ids = Vec::with_capacity(chosen.len());
        for (id, offer) in chosen {
            nb.offers.remove(&id);
            nb.outstanding.insert(
                id,
                AskOutstanding {
                    author_tag: offer.author_tag,
                    hops_left: offer.hops_left,
                    sent_mono_ms: clock.mono_ms,
                },
            );
            ids.push(id);
        }
        sends.push((
            link,
            SpreadFrame::Want {
                sender: nb.own_code,
                class: CLASS_ASK,
                ids,
            },
        ));
    }

    pub(super) fn tick(&mut self, clock: Clock) -> Vec<(LinkId, SpreadFrame)> {
        let mut sends = Vec::new();
        // 1. Expire old held items.
        self.held.retain(|_, item| !item.is_expired(clock));
        // 2. Prune forgotten neighbour budgets.
        self.keys.retain(|_, ks| {
            ks.live_links > 0
                || ks
                    .last_down_ms
                    .is_some_and(|t| clock.mono_ms.saturating_sub(t) < ASK_REMEMBER_NEIGHBOUR_MS)
        });
        // 3. Expire timed-out outstanding wants and stale late wants.
        let mut link_ids: Vec<LinkId> = self.links.keys().copied().collect();
        link_ids.sort_by_key(|l| l.0);
        for &link in &link_ids {
            let mut timed_out = Vec::new();
            let neighbour = {
                let nb = self.links.get_mut(&link).unwrap();
                nb.late_wants.retain(|w| {
                    clock.mono_ms.saturating_sub(w.expired_mono_ms) < ASK_LATE_ACCEPT_MS
                });
                nb.offers.retain(|id, o| {
                    !self.held.contains_key(id)
                        && !self.seen.contains(id)
                        && u64::from(o.age_secs)
                            .saturating_add(clock.mono_ms.saturating_sub(o.received_mono_ms) / 1000)
                            < REQUEST_LIFETIME_SECS
                });
                nb.outstanding.retain(|id, os| {
                    if clock.mono_ms.saturating_sub(os.sent_mono_ms) >= ASK_WANT_TIMEOUT_MS {
                        timed_out.push((*id, *os));
                        false
                    } else {
                        true
                    }
                });
                for (id, os) in &timed_out {
                    if nb.late_wants.len() >= MAX_ASK_LATE_WANTS {
                        nb.late_wants.pop_front();
                    }
                    nb.late_wants.push_back(AskLateWant {
                        id: *id,
                        author_tag: os.author_tag,
                        hops_left: os.hops_left,
                        expired_mono_ms: clock.mono_ms,
                    });
                }
                nb.neighbour
            };
            for (id, _) in timed_out {
                self.key_state(neighbour, clock.mono_ms).record_unanswered(
                    id,
                    clock.mono_ms,
                    false,
                );
            }
        }
        // 4. Flush batched Have frames and periodic Have repeats.
        for &link in &link_ids {
            let batch_due = self.links.get(&link).is_some_and(|nb| {
                nb.pending_have_since_ms
                    .is_some_and(|t| clock.mono_ms.saturating_sub(t) >= ASK_HAVE_BATCH_MS)
            });
            if batch_due {
                let (own_code, ids) = {
                    let nb = self.links.get_mut(&link).unwrap();
                    nb.pending_have_since_ms = None;
                    let ids: Vec<MessageId> = nb.pending_have.drain(..).collect();
                    (nb.own_code, ids)
                };
                let mut entries = Vec::new();
                for id in ids {
                    if let Some(item) = self.held.get(&id).filter(|it| it.offerable(clock)) {
                        let nb = self.links.get_mut(&link).unwrap();
                        if !nb.peer_has.contains(&id)
                            && nb.peer_knows.get(&id).copied().unwrap_or(0) < item.hops
                        {
                            nb.raise_peer_knows(id, item.hops);
                            entries.push(
                                item.wire
                                    .have_entry(item.hops, item.age_secs(clock.mono_ms)),
                            );
                        }
                    }
                }
                for chunk in entries.chunks(MAX_HAVE_ITEMS) {
                    sends.push((
                        link,
                        SpreadFrame::Have {
                            sender: own_code,
                            class: CLASS_ASK,
                            entries: chunk.to_vec(),
                        },
                    ));
                }
            }
            let repeat_due = self
                .links
                .get(&link)
                .is_some_and(|nb| clock.mono_ms >= nb.next_repeat_ms);
            if repeat_due {
                let (own_code, entries) = {
                    let nb = self.links.get_mut(&link).unwrap();
                    if !nb.got_want_since_repeat {
                        nb.repeat_interval_ms = nb
                            .repeat_interval_ms
                            .saturating_mul(2)
                            .min(ASK_HAVE_REPEAT_MAX_MS);
                    }
                    nb.got_want_since_repeat = false;
                    nb.next_repeat_ms = clock.mono_ms.saturating_add(nb.repeat_interval_ms);
                    let mut list: Vec<HaveEntry> = self
                        .held
                        .iter()
                        .filter(|(id, item)| item.offerable(clock) && !nb.peer_has.contains(id))
                        .map(|(_, item)| {
                            item.wire
                                .have_entry(item.hops, item.age_secs(clock.mono_ms))
                        })
                        .collect();
                    list.sort_by_key(|e| e.age_secs);
                    list.truncate(MAX_HAVE_ITEMS);
                    (nb.own_code, list)
                };
                if !entries.is_empty() {
                    sends.push((
                        link,
                        SpreadFrame::Have {
                            sender: own_code,
                            class: CLASS_ASK,
                            entries,
                        },
                    ));
                }
            }
            self.flush_link_wants(clock, link, &mut sends);
        }
        sends
    }

    pub(super) fn export_carried(&self, clock: Clock) -> Vec<PlainAskCarried> {
        let mut out = Vec::new();
        for item in self.held.values() {
            if item.is_expired(clock) {
                continue;
            }
            out.push(PlainAskCarried {
                wire: item.wire.wire_bytes().to_vec(),
                hops: item.hops,
                age_secs: item.age_secs(clock.mono_ms),
                own: item.own,
                delivered: item.delivered_to_ask,
            });
        }
        out
    }

    pub(super) fn restore_carried(
        &mut self,
        carried: &[PlainAskCarried],
        downtime_secs: u64,
        clock: Clock,
    ) {
        for saved in carried {
            if self.held.len() >= MAX_HELD_ASK_ITEMS {
                break;
            }
            let Ok(wire) = AskWire::decode_verified(&saved.wire) else {
                continue;
            };
            let age_secs = u64::from(saved.age_secs).saturating_add(downtime_secs);
            if age_secs >= REQUEST_LIFETIME_SECS {
                continue;
            }
            if let Some(now) = clock.wall_secs
                && now >= u64::from(wire.sent_secs()).saturating_add(REQUEST_LIFETIME_SECS)
            {
                continue;
            }
            let id = wire.spread_id();
            self.held.insert(
                id,
                HeldAskItem {
                    wire,
                    hops: saved.hops.min(MAX_HOPS),
                    age_base_ms: age_secs.saturating_mul(1000),
                    arrived_mono_ms: clock.mono_ms,
                    own: saved.own,
                    delivered_to_ask: saved.delivered,
                    retry_pending: !saved.delivered && !saved.own,
                    retry_after_ms: 0,
                },
            );
            self.seen.insert(id);
        }
    }

    #[cfg(test)]
    pub(super) fn held_len(&self) -> usize {
        self.held.len()
    }

    #[cfg(test)]
    pub(super) fn seen_len(&self) -> usize {
        self.seen.len()
    }

    #[cfg(test)]
    pub(super) fn tracked_carrier_authors(&self) -> usize {
        self.limiter.tracked_authors()
    }

    #[cfg(test)]
    pub(super) fn has_held(&self, id: &MessageId) -> bool {
        self.held.contains_key(id)
    }

    #[cfg(test)]
    pub(super) fn peer_muted(&self, key: &NeighbourKey, mono_ms: u64) -> bool {
        self.keys.get(key).is_some_and(|ks| ks.is_muted(mono_ms))
    }
}

// ---- Node-level Ask state inside `NearbyInner` -------------------------------------------

pub(super) struct AskNodeState {
    pub(super) state: AskState,
    /// Raw `AskState::export()` bytes read from disk when the wall clock was untrusted,
    /// kept verbatim so a save without a clock never wipes saved ask rows.
    pub(super) saved_bytes: Option<Zeroizing<Vec<u8>>>,
    pub(super) authoritative: bool,
    pub(super) revision: u64,
    /// Bumped on every local change to ask state, day keys, or blocks so the async
    /// save-before-receive worker detects concurrent user commands cleanly.
    pub(super) mutation_seq: u64,
    /// Peer day key -> when that day ends, for `day_ended`.
    pub(super) peer_day_ends: BTreeMap<PublicKey, u64>,
    /// Sealed steps whose save failed, with the change number a save must reach: each
    /// is offered once it is on disk.
    unoffered: Vec<(u64, Vec<u8>)>,
    pub(super) spreader: AskSpreader,
    stranger_write_stamps: VecDeque<u64>,
}

fn clone_identity(identity: &Identity) -> Result<Identity> {
    let seed = Zeroizing::new(*identity.seed_bytes());
    Identity::from_seed(*seed).map_err(|_| anyhow::anyhow!("could not clone node identity"))
}

/// Make the ask state block exactly the keys the Nearby list blocks: the two are
/// saved and restored apart, and can differ after a restart.
fn mirror_blocks(state: &mut AskState, blocked: &[PublicKey], now_secs: u64) {
    let current = state.blocked_days();
    if current.len() == blocked.len() && blocked.iter().all(|key| current.contains(key)) {
        return;
    }
    let gone: Vec<PublicKey> = current
        .iter()
        .filter(|key| !blocked.contains(key))
        .copied()
        .collect();
    for key in gone {
        state.unblock(&key);
    }
    for key in blocked {
        // A list longer than the core's is covered by the drop before `receive`.
        let _ = state.block(*key, now_secs);
    }
}

/// For a phone with Nearby off: `saved` cut down to the agreed rows the app has not
/// saved yet, or `None` when there are none. A `forget` contact counts as saved.
pub(super) fn unsaved_agreed_only(
    identity: &Identity,
    saved: &[u8],
    forget: Option<NodeId>,
) -> Option<Vec<u8>> {
    let id = clone_identity(identity).ok()?;
    let mut state = AskState::restore(saved, id, Box::new(SodiumRandom)).ok()?;
    if let Some(contact) = forget {
        for row_id in unsaved_rows_of(&state, 0, contact) {
            let _ = state.confirm_card_saved(0, &row_id);
        }
    }
    state.keep_only_unsaved_agreed().then(|| state.export())
}

/// The agreed, not yet saved rows that hold `contact`'s card.
fn unsaved_rows_of(
    state: &AskState,
    now_secs: u64,
    contact: NodeId,
) -> Vec<[u8; REQUEST_NUMBER_BYTES]> {
    state
        .rows(now_secs, &[])
        .into_iter()
        .filter(|r| r.state == RowState::Agreed && !r.contact_saved)
        .filter(|r| {
            r.peer_card
                .as_ref()
                .is_some_and(|c| c.key.node_id() == contact)
        })
        .map(|r| r.row_id)
        .collect()
}

impl AskNodeState {
    /// Restore `AskState` FIRST (before `DayIdentityManager::restore`), returning the
    /// `AskNodeState` whose `needed_day_keys(now)` must be handed to `DayIdentityManager::restore`.
    pub(super) fn open(
        identity: &Identity,
        plain: Option<&PlainState>,
        wall_secs: Option<u64>,
        downtime_secs: u64,
        blocked_keys: &[PublicKey],
    ) -> Result<Self> {
        let mut saved_bytes: Option<Zeroizing<Vec<u8>>> = None;
        let mut authoritative = true;
        let mut revision = 0_u64;
        let mut peer_day_ends: BTreeMap<PublicKey, u64> = BTreeMap::new();
        let mut spreader = AskSpreader::new(wall_secs.unwrap_or(0));

        let mut state = AskState::new(clone_identity(identity)?, None, Box::new(SodiumRandom))
            .map_err(|e| anyhow::anyhow!("failed to initialize ask state: {e}"))?;

        if let Some(plain) = plain {
            revision = plain.ask_revision;
            for entry in &plain.ask_peer_day_ends {
                if let Ok(key) = entry.author.parse::<PublicKey>() {
                    peer_day_ends.insert(key, entry.day_end_secs);
                }
            }
            if !plain.ask_state.is_empty() {
                if let Some(now) = wall_secs {
                    match AskState::restore(
                        &plain.ask_state,
                        clone_identity(identity)?,
                        Box::new(SodiumRandom),
                    ) {
                        Ok(mut restored) => {
                            restored.tick(now);
                            state = restored;
                        }
                        Err(_) => {
                            // Corrupted ask blob: keep node starting cleanly.
                        }
                    }
                } else {
                    saved_bytes = Some(Zeroizing::new(plain.ask_state.clone()));
                    authoritative = false;
                }
            }
            if wall_secs.is_some() {
                let clock = Clock {
                    mono_ms: 0,
                    wall_secs,
                };
                spreader.restore_carried(&plain.ask_carried, downtime_secs, clock);
            }
        }

        let _ = state.set_own_card_name(None);
        if let Some(now) = wall_secs {
            mirror_blocks(&mut state, blocked_keys, now);
        }

        let mut node_state = Self {
            state,
            saved_bytes,
            authoritative,
            revision,
            mutation_seq: 0,
            peer_day_ends,
            unoffered: Vec::new(),
            spreader,
            stranger_write_stamps: VecDeque::new(),
        };
        if let Some(now) = wall_secs {
            node_state.seed_own_wires(Clock {
                mono_ms: 0,
                wall_secs: Some(now),
            });
        }
        Ok(node_state)
    }

    pub(super) fn needed_day_keys(&self, now_secs: u64) -> Vec<PublicKey> {
        self.state.needed_day_keys(now_secs)
    }

    /// Re-seed every active/completed own sealed step wire into class-2 spreading so
    /// spreading resends the exact same bytes after a restart.
    pub(super) fn seed_own_wires(&mut self, clock: Clock) {
        let Some(now) = clock.wall_secs else {
            return;
        };
        let rows = self.state.rows(now, &[]);
        let mut wires = Vec::new();
        for row in &rows {
            if now < row.expires_at_secs
                && let Some(wire) = self.state.stored_step_wire(&row.my_day, &row.peer_day)
            {
                wires.push(wire.to_vec());
            }
        }
        for wire in wires {
            let _ = self.spreader.insert_own(&wire, clock, false);
        }
    }

    pub(super) fn prune_ended_own_wires(&mut self, now_secs: u64) {
        let rows = self.state.rows(now_secs, &[]);
        let mut active_own = HashSet::new();
        for row in &rows {
            if now_secs < row.expires_at_secs
                && let Some(wire) = self.state.stored_step_wire(&row.my_day, &row.peer_day)
                && let Some(id) = ask_id_from_wire(wire)
            {
                active_own.insert(id);
            }
        }
        self.spreader.retain_own_ids(&active_own);
    }

    pub(super) fn note_channel_message(&mut self, msg: &NearbyMessage, now_secs: u64, offset: i32) {
        if nearby_name_fakes_signs(msg.name()) {
            return;
        }
        let author = msg.author();
        let sent = u64::from(msg.sent_secs());
        let peer_day_end = next_local_4am(sent, |_| offset);
        let valid_until =
            next_local_4am(now_secs, |_| offset).max(sent.saturating_add(MESSAGE_LIFETIME_SECS));
        let _ = self.state.note_seen_today(author, valid_until, msg.name());
        self.record_peer_day_end(author, peer_day_end, now_secs);
    }

    fn record_peer_day_end(&mut self, author: PublicKey, day_end_secs: u64, now_secs: u64) {
        if let Some(old) = self.peer_day_ends.get_mut(&author) {
            *old = (*old).min(day_end_secs);
            return;
        }
        if self.peer_day_ends.len() >= MAX_PEER_DAY_ENDS {
            self.peer_day_ends
                .retain(|_, day_end| now_secs < day_end.saturating_add(PAIR_MEMORY_SECS));
            if self.peer_day_ends.len() >= MAX_PEER_DAY_ENDS
                && let Some(oldest) = self
                    .peer_day_ends
                    .iter()
                    .min_by_key(|(_, day_end)| **day_end)
                    .map(|(k, _)| *k)
            {
                self.peer_day_ends.remove(&oldest);
            }
        }
        self.peer_day_ends.insert(author, day_end_secs);
    }

    pub(super) fn ended_peer_days(&self, now_secs: u64) -> Vec<PublicKey> {
        self.peer_day_ends
            .iter()
            .filter_map(|(k, day_end)| (*day_end <= now_secs).then_some(*k))
            .collect()
    }

    pub(super) fn export_peer_day_ends(&self, now_secs: Option<u64>) -> Vec<PlainPeerDayEnd> {
        self.peer_day_ends
            .iter()
            .filter(|(_, day_end)| {
                now_secs.is_none_or(|now| now < day_end.saturating_add(PAIR_MEMORY_SECS))
            })
            .map(|(k, &day_end_secs)| PlainPeerDayEnd {
                author: k.to_string(),
                day_end_secs,
            })
            .collect()
    }

    fn stranger_writes_in_window(&mut self, mono_ms: u64) -> usize {
        while self
            .stranger_write_stamps
            .front()
            .is_some_and(|t| mono_ms.saturating_sub(*t) >= MS_PER_MIN)
        {
            self.stranger_write_stamps.pop_front();
        }
        self.stranger_write_stamps.len()
    }

    /// Offer `wire` after the save that did not happen now.
    fn offer_once_saved(&mut self, wanted: u64, wire: Vec<u8>) {
        if self.unoffered.len() >= MAX_UNOFFERED {
            self.unoffered.remove(0);
        }
        self.unoffered.push((wanted, wire));
    }

    /// The waiting steps a save up to `saved_seq` has covered, if their row still has them.
    fn take_saved_unoffered(&mut self, saved_seq: u64, now_secs: u64) -> Vec<Vec<u8>> {
        if self.unoffered.is_empty() {
            return Vec::new();
        }
        let rows = self.state.rows(now_secs, &[]);
        let (saved, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.unoffered)
            .into_iter()
            .partition(|(wanted, _)| *wanted <= saved_seq);
        self.unoffered = waiting;
        saved
            .into_iter()
            .map(|(_, wire)| wire)
            .filter(|wire| {
                rows.iter().any(|row| {
                    now_secs < row.expires_at_secs
                        && self.state.stored_step_wire(&row.my_day, &row.peer_day)
                            == Some(wire.as_slice())
                })
            })
            .collect()
    }

    fn record_stranger_write(&mut self, mono_ms: u64) {
        self.stranger_writes_in_window(mono_ms);
        self.stranger_write_stamps.push_back(mono_ms);
    }
}

impl NearbyInner {
    /// Always call before `days.prune`, `days.ensure_key`, `days.compose_message`, or `days.export`.
    pub(super) fn sync_needed_day_keys(&mut self, now_secs: u64) {
        let needed = self.ask.needed_day_keys(now_secs);
        self.days.set_needed_day_keys(&needed);
    }

    /// Keep the core's block list equal to this phone's single block list.
    pub(super) fn sync_ask_blocks(&mut self, now_secs: u64) {
        let blocked: Vec<PublicKey> = self
            .blocked
            .keys()
            .filter_map(|hex| hex.parse().ok())
            .collect();
        mirror_blocks(&mut self.ask.state, &blocked, now_secs);
    }

    /// Note the held channel messages for Ask to chat (who may ask, and their day end).
    fn note_held_messages(&mut self, now_secs: u64, offset: i32) {
        let msgs: Vec<NearbyMessage> = self
            .spread
            .visible_messages()
            .into_iter()
            .cloned()
            .collect();
        for msg in &msgs {
            if !self.days.is_own_author(&msg.author()) {
                self.ask.note_channel_message(msg, now_secs, offset);
            }
        }
    }

    /// When a clockless device later gains a trusted clock, restore AskState FIRST and
    /// DayIdentityManager SECOND with `needed_day_keys`, then note held channel messages.
    pub(super) fn maybe_restore_delayed(
        &mut self,
        identity: &Identity,
        now_secs: u64,
        mono_ms: u64,
        offset: i32,
    ) -> bool {
        let mut restored_any = false;
        if !self.ask.authoritative {
            if let Some(bytes) = self.ask.saved_bytes.take()
                && let Ok(id_copy) = clone_identity(identity)
                && let Ok(mut restored) = AskState::restore(&bytes, id_copy, Box::new(SodiumRandom))
            {
                restored.tick(now_secs);
                self.ask.state = restored;
            }
            self.ask.authoritative = true;
            restored_any = true;
        }
        if !self.days_authoritative {
            let needed = self.ask.needed_day_keys(now_secs);
            if let Some(bytes) = self.saved_day_keys.take()
                && let Ok(mut days) = DayIdentityManager::restore(&bytes, Some(now_secs), &needed)
            {
                days.accept_rules(RULES_VERSION);
                self.days = days;
            }
            self.days.set_needed_day_keys(&needed);
            self.days_authoritative = true;
            self.day_signs_seen = self
                .days
                .current_public_key(now_secs)
                .map(|k| author_signs(&k));
            restored_any = true;
        }
        if restored_any {
            self.sync_ask_blocks(now_secs);
            self.note_held_messages(now_secs, offset);
            self.sync_needed_day_keys(now_secs);
            self.ask.seed_own_wires(Clock {
                mono_ms,
                wall_secs: Some(now_secs),
            });
            self.ask.spreader.wake_retries();
        }
        restored_any
    }
}

// ---- Formatting & error mapping ----------------------------------------------------------

fn parse_row_id(id: &str) -> Result<[u8; REQUEST_NUMBER_BYTES]> {
    let bytes = hex::decode(id).map_err(|_| err("nearby_ask_not_found"))?;
    <[u8; REQUEST_NUMBER_BYTES]>::try_from(bytes.as_slice())
        .map_err(|_| err("nearby_ask_not_found"))
}

fn row_state_str(state: RowState) -> &'static str {
    match state {
        RowState::Asked => "asked",
        RowState::Waiting => "waiting",
        RowState::YesSent => "yes_sent",
        RowState::Agreed => "agreed",
        RowState::NotNow => "not_now",
        RowState::NoAnswer => "no_answer",
        RowState::Expired => "expired",
    }
}

fn row_direction_str(row: &AskRow) -> &'static str {
    // Contract ("Both ask at once"): when both asked at once, the node shows one row
    // (the `out` one) going to `agreed`. While still waiting for step 3 (`yes_sent`),
    // or if capped into `waiting`, or if `yes_sent` expires, use `"in"` so every
    // (direction, state) pair matches the contract state table.
    match row.direction {
        RowDirection::Out => "out",
        RowDirection::In if row.also_asked && row.state == RowState::Agreed => "out",
        RowDirection::In => "in",
    }
}

/// `no_room`: agreed, but the contact list was full, so there is no contact yet.
fn row_to_json(row: &AskRow, no_room: bool) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("id".into(), json!(hex::encode(row.row_id)));
    map.insert("direction".into(), json!(row_direction_str(row)));
    map.insert("author".into(), json!(row.peer_day.to_string()));
    map.insert("name".into(), json!(row.name));
    map.insert("signs".into(), json!(author_signs(&row.peer_day)));
    map.insert(
        "asked_at_ms".into(),
        json!(row.asked_at_secs.saturating_mul(1000)),
    );
    map.insert(
        "expires_at_ms".into(),
        json!(row.expires_at_secs.saturating_mul(1000)),
    );
    let state = if no_room {
        "no_room"
    } else {
        row_state_str(row.state)
    };
    map.insert("state".into(), json!(state));
    map.insert("day_ended".into(), json!(row.day_ended));
    if row.state == RowState::Agreed && !no_room {
        if let Some(card) = &row.peer_card {
            map.insert("contact".into(), json!(card.key.node_id()));
            map.insert("public_key".into(), json!(card.key));
            if let Some(card_name) = &card.name {
                map.insert("card_name".into(), json!(card_name));
            }
        }
        map.insert("contact_saved".into(), json!(row.contact_saved));
    }
    Value::Object(map)
}

fn map_ask_error(error: AskError) -> anyhow::Error {
    err(match error {
        AskError::PeerNotSeenToday => "nearby_ask_unknown",
        AskError::InvalidAuthor => "nearby_ask_own",
        AskError::Blocked => "nearby_ask_blocked",
        AskError::PairAlreadyRequested => "nearby_ask_again",
        AskError::SenderRateLimited => "nearby_ask_too_many",
        AskError::TooManyOpen | AskError::StateFull => "nearby_ask_full",
        AskError::NoSuchRow => "nearby_ask_not_found",
        AskError::SwitchOff => "nearby_ask_off",
        AskError::WrongState | AskError::NoPendingRequest => "nearby_ask_wrong_state",
        AskError::TimestampOutOfRange => "nearby_clock",
        AskError::MissingDayIdentity => "nearby_ask_wrong_state",
        AskError::BlockListFull => "Block list is full on this phone.",
        _ => "nearby_ask_wrong_state",
    })
}

fn agreed_event_details(
    row_id: [u8; REQUEST_NUMBER_BYTES],
    card: &ContactCard,
    name: &str,
    signs: &str,
) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("id".into(), json!(hex::encode(row_id)));
    map.insert("contact".into(), json!(card.key.node_id()));
    map.insert("public_key".into(), json!(card.key));
    if let Some(card_name) = &card.name {
        map.insert("card_name".into(), json!(card_name));
    }
    map.insert("name".into(), json!(name));
    map.insert("signs".into(), json!(signs));
    Value::Object(map)
}

// ---- Hooks on `NearbyRuntime` and `State` ------------------------------------------------

impl NearbyRuntime {
    pub(super) fn start_ask_worker(self: &Arc<Self>, weak: Weak<State>) {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<AskCommitItem>(ASK_COMMIT_QUEUE_CAP);
        *self.ask_commit_tx.lock().unwrap() = Some(tx);
        let runtime = self.clone();
        tokio::spawn(async move {
            while let Some(item) = rx.recv().await {
                let Some(state) = weak.upgrade() else {
                    break;
                };
                state.nearby_ask_commit_item(&runtime, item).await;
            }
        });
    }

    pub(super) fn submit_ask_commits(&self, items: Vec<AskCommitItem>) {
        if items.is_empty() {
            return;
        }
        let sender = self.ask_commit_tx.lock().unwrap().clone();
        if let Some(tx) = sender {
            for item in items {
                let id = item.id;
                if tx.try_send(item).is_err() {
                    let mono = self.mono_ms();
                    self.inner
                        .lock()
                        .unwrap()
                        .ask
                        .spreader
                        .note_retryable(&id, mono.saturating_add(ASK_RETRY_SPACING_MS));
                }
            }
        }
    }
}

impl State {
    fn nearby_ask_send_frames(
        &self,
        runtime: &Arc<NearbyRuntime>,
        sends: Vec<(LinkId, SpreadFrame)>,
    ) {
        for (link, frame) in sends {
            if let Ok(bytes) = frame.encode() {
                self.nearby_enqueue(runtime, link, WriterItem::AskFrame(bytes));
            }
        }
    }

    /// Pin every `Agreed && !contact_saved` contact that is not pinned: at start, so a
    /// crash before `nearby_ask_saved` never loses one, and on the tick, for a row that
    /// found the contact list full. At start every such row is offered again; on the
    /// tick only a row that gains a place is announced.
    pub(super) fn nearby_ask_pin_unsaved_contacts(&self, announce_existing: bool) {
        let Ok(runtime) = self.nearby_arc() else {
            return;
        };
        let clock = runtime.clock();
        let Some(now) = clock.wall_secs else {
            return;
        };
        let cards: Vec<(
            [u8; REQUEST_NUMBER_BYTES],
            ContactCard,
            bool,
            String,
            String,
        )> = {
            let inner = runtime.inner.lock().unwrap();
            let blocked = &inner.blocked;
            inner
                .ask
                .state
                .rows(now, &[])
                .into_iter()
                .filter(|r| {
                    r.state == RowState::Agreed
                        && !r.contact_saved
                        && !blocked.contains_key(&r.peer_day.to_string())
                })
                .filter_map(|r| {
                    let card = r.peer_card?;
                    let pinned = self
                        .contacts
                        .read()
                        .unwrap()
                        .contains_key(&card.key.node_id());
                    Some((r.row_id, card, pinned, r.name, author_signs(&r.peer_day)))
                })
                .collect()
        };
        for (row_id, card, was_pinned, name, signs) in cards {
            let added = match self.add_contact(card.key) {
                Ok(reply) => reply["added"] == true,
                Err(_) => false,
            };
            if !added && !(announce_existing && was_pinned) {
                continue;
            }
            let revision = {
                let mut inner = runtime.inner.lock().unwrap();
                inner.ask.revision = inner.ask.revision.saturating_add(1);
                inner.ask.mutation_seq = inner.ask.mutation_seq.saturating_add(1);
                inner.mark_dirty();
                inner.ask.revision
            };
            self.emit(
                "nearby_ask_agreed",
                agreed_event_details(row_id, &card, &name, &signs),
            );
            self.emit("nearby_asks_changed", json!({"revision": revision}));
        }
    }

    /// Whether there is no place for one more contact.
    fn nearby_contacts_full(&self) -> bool {
        self.contacts.read().unwrap().len() >= MAX_CONTACTS
    }

    /// Note the restored notes once the UTC offset of this start is known.
    pub(super) fn nearby_note_restored(&self) {
        let Ok(runtime) = self.nearby_arc() else {
            return;
        };
        let offset = self.nearby_offset();
        if let Some(now) = runtime.clock().wall_secs {
            runtime
                .inner
                .lock()
                .unwrap()
                .note_held_messages(now, offset);
        }
    }

    /// The person deleted `contact`: a row still waiting to be saved counts as saved,
    /// so that the next start does not pin the contact again. Fails when that change
    /// cannot be written, so a failed delete cannot let the contact come back.
    pub(super) async fn nearby_ask_forget_contact(&self, contact: NodeId) -> Result<()> {
        let Ok(runtime) = self.nearby_arc() else {
            return nearby::NearbyRuntime::discard_saved_at(
                &self.nearby_file,
                &self.identity,
                Some(contact),
            )
            .map_err(|_| err("nearby_not_saved"));
        };
        let Some(now) = runtime.clock().wall_secs else {
            return Ok(());
        };
        let (revision, must_save) = {
            let mut inner = runtime.inner.lock().unwrap();
            let rows = unsaved_rows_of(&inner.ask.state, now, contact);
            if rows.is_empty() {
                (None, inner.dirty_seq > inner.saved_seq)
            } else {
                for row_id in rows {
                    let _ = inner.ask.state.confirm_card_saved(now, &row_id);
                }
                inner.ask.revision = inner.ask.revision.saturating_add(1);
                inner.ask.mutation_seq = inner.ask.mutation_seq.saturating_add(1);
                inner.mark_dirty();
                (Some(inner.ask.revision), true)
            }
        };
        if must_save {
            runtime
                .save_own_now(self.identity.clone())
                .await
                .map_err(|_| err("nearby_not_saved"))?;
        }
        if let Some(revision) = revision {
            self.emit("nearby_asks_changed", json!({"revision": revision}));
        }
        Ok(())
    }

    pub(super) fn nearby_ask_on_neighbour_up(
        &self,
        runtime: &Arc<NearbyRuntime>,
        link: LinkId,
        neighbour: NeighbourKey,
        medium: LinkMedium,
        own_code: Code,
        peer_code: Code,
    ) {
        let clock = runtime.clock();
        let sends = runtime
            .inner
            .lock()
            .unwrap()
            .ask
            .spreader
            .neighbour_up(clock, link, neighbour, medium, own_code, peer_code);
        self.nearby_ask_send_frames(runtime, sends);
    }

    pub(super) fn nearby_ask_on_neighbour_down(&self, runtime: &Arc<NearbyRuntime>, link: LinkId) {
        let mono = runtime.mono_ms();
        runtime
            .inner
            .lock()
            .unwrap()
            .ask
            .spreader
            .neighbour_down(link, mono);
    }

    pub(super) fn nearby_ask_on_private_activity(
        &self,
        runtime: &Arc<NearbyRuntime>,
        link: LinkId,
    ) {
        let mono = runtime.mono_ms();
        runtime
            .inner
            .lock()
            .unwrap()
            .ask
            .spreader
            .private_activity(link, mono);
    }

    pub(super) fn nearby_ask_on_frame(
        &self,
        runtime: &Arc<NearbyRuntime>,
        link: LinkId,
        frame: SpreadFrame,
    ) {
        let clock = runtime.clock();
        let res = {
            let mut inner = runtime.inner.lock().unwrap();
            let inner = &mut *inner;
            let ask_state = &inner.ask.state;
            let spread = &inner.spread;
            let seen_fn = |author: &PublicKey| -> bool {
                if let Some(now) = clock.wall_secs {
                    ask_state.peer_seen_today(author, now)
                } else {
                    spread
                        .visible_messages()
                        .iter()
                        .any(|m| &m.author() == author)
                }
            };
            inner
                .ask
                .spreader
                .handle_frame(clock, link, frame, &seen_fn)
        };
        self.nearby_ask_send_frames(runtime, res.sends);
        runtime.submit_ask_commits(res.to_commit);
    }

    pub(super) async fn nearby_ask_tick(&self, runtime: &Arc<NearbyRuntime>) {
        let clock = runtime.clock();
        let offset = self.nearby_offset();
        let mut revision_changed: Option<u64> = None;
        let (sends, retries) = {
            let mut inner = runtime.inner.lock().unwrap();
            if let Some(now) = clock.wall_secs {
                inner.maybe_restore_delayed(&self.identity, now, clock.mono_ms, offset);
                inner.age_blocks(now);
                let before_summary: Vec<([u8; REQUEST_NUMBER_BYTES], RowState, bool)> = inner
                    .ask
                    .state
                    .rows(now, &[])
                    .into_iter()
                    .map(|r| (r.row_id, r.state, r.contact_saved))
                    .collect();
                inner.ask.state.tick(now);
                inner.sync_needed_day_keys(now);
                // Day-key pruning and the file write that follows it are done by
                // `nearby_drop_old_keys` right after this, so a dropped key is saved.
                let after_summary: Vec<([u8; REQUEST_NUMBER_BYTES], RowState, bool)> = inner
                    .ask
                    .state
                    .rows(now, &[])
                    .into_iter()
                    .map(|r| (r.row_id, r.state, r.contact_saved))
                    .collect();
                if before_summary != after_summary {
                    inner.ask.prune_ended_own_wires(now);
                    inner.ask.revision = inner.ask.revision.saturating_add(1);
                    inner.ask.mutation_seq = inner.ask.mutation_seq.saturating_add(1);
                    inner.mark_dirty();
                    revision_changed = Some(inner.ask.revision);
                }
            }
            let mut sends = inner.ask.spreader.tick(clock);
            if let Some(now) = clock.wall_secs {
                let saved_seq = inner.saved_seq;
                for wire in inner.ask.take_saved_unoffered(saved_seq, now) {
                    sends.extend(inner.ask.spreader.insert_own(&wire, clock, false));
                }
            }
            let retries = inner.ask.spreader.due_retries(clock.mono_ms);
            (sends, retries)
        };
        self.nearby_ask_pin_unsaved_contacts(false);
        self.nearby_ask_send_frames(runtime, sends);
        runtime.submit_ask_commits(retries);
        if let Some(rev) = revision_changed {
            self.emit("nearby_asks_changed", json!({"revision": rev}));
        }
    }

    /// Save-before-receive atomic commit for one incoming class-2 step:
    /// 1. Simulate `AskState::receive` on a clone under brief `inner` lock.
    /// 2. If dropped or unchanged (e.g. repeated `Yes` resending an already-saved `Done`),
    ///    perform ZERO disk writes.
    /// 3. Otherwise build `PlainState` with the new `AskState` and `needed_day_keys`, drop
    ///    the `inner` lock, seal and write on a blocking worker, and ONLY after the write
    ///    succeeds swap into `inner.ask`, pin the contact, emit events, and send any reply step.
    pub(super) async fn nearby_ask_commit_item(
        &self,
        runtime: &Arc<NearbyRuntime>,
        item: AskCommitItem,
    ) {
        let offset = self.nearby_offset();
        let blocked_contacts = self.blocks.lock().unwrap().list();
        for _attempt in 0..4 {
            let write_turn = runtime.writing.clone().lock_owned().await;
            let clock = runtime.clock();
            let mono = clock.mono_ms;

            enum Prep {
                Skip,
                RetryAfter(u64),
                ResendOnly(Vec<Vec<u8>>),
                Commit {
                    start_mutation_seq: u64,
                    now_secs: u64,
                    candidate: Box<AskState>,
                    actions: Vec<AskAction>,
                    signer_day: Option<PublicKey>,
                    plain: Box<PlainState>,
                    snapshot_seq: u64,
                },
            }

            let prep = {
                let mut inner = runtime.inner.lock().unwrap();
                let Some(now) = clock.wall_secs else {
                    inner
                        .ask
                        .spreader
                        .note_retryable(&item.id, mono.saturating_add(ASK_RETRY_SPACING_MS));
                    drop(inner);
                    drop(write_turn);
                    return;
                };
                inner.maybe_restore_delayed(&self.identity, now, mono, offset);
                // The Nearby block list decides: the ask state's copy can lag behind.
                let blocked = !inner.blocked.is_empty()
                    && AskWire::decode_verified(&item.wire)
                        .is_ok_and(|w| inner.blocked.contains_key(&w.author().to_string()));
                if inner.ask.spreader.is_delivered(&item.id) {
                    Prep::Skip
                } else if blocked {
                    inner.ask.spreader.note_delivered(&item.id);
                    Prep::Skip
                } else {
                    let start_mutation_seq = inner.ask.mutation_seq;
                    let before_bytes = inner.ask.state.export();
                    let mut candidate = match clone_identity(&self.identity).ok().and_then(|id| {
                        AskState::restore(&before_bytes, id, Box::new(SodiumRandom)).ok()
                    }) {
                        Some(candidate) => candidate,
                        None => {
                            drop(inner);
                            drop(write_turn);
                            return;
                        }
                    };
                    candidate.set_blocked_contacts(blocked_contacts.clone());
                    let outcome = {
                        let identities = inner.days.retained_identities();
                        candidate.receive(now, &item.wire, &identities)
                    };
                    let after_bytes = candidate.export();
                    let retryable_drop = outcome.dropped.is_some() && outcome.retryable;
                    if retryable_drop {
                        inner
                            .ask
                            .spreader
                            .note_retryable(&item.id, mono.saturating_add(ASK_RETRY_SPACING_MS));
                        Prep::Skip
                    } else if after_bytes == before_bytes {
                        // E.g. a repeated Yes on an already-completed ask or a replayed
                        // step: zero state change -> zero disk writes. A repeated Yes
                        // still gets the one existing Done bytes back, rate-limited.
                        inner.ask.spreader.note_delivered(&item.id);
                        let resends: Vec<Vec<u8>> = if outcome.dropped.is_some() {
                            Vec::new()
                        } else {
                            outcome
                                .actions
                                .into_iter()
                                .filter_map(|a| match a {
                                    AskAction::Send(w) => Some(w),
                                    _ => None,
                                })
                                .collect()
                        };
                        Prep::ResendOnly(resends)
                    } else if inner.ask.stranger_writes_in_window(mono)
                        >= STRANGER_WRITE_MAX_PER_MIN
                    {
                        Prep::RetryAfter(mono.saturating_add(ASK_RETRY_SPACING_MS))
                    } else {
                        let signer_day = if outcome.dropped.is_some() {
                            None
                        } else {
                            outcome.actions.iter().find_map(|a| match a {
                                AskAction::Send(w) => {
                                    AskWire::decode_verified(w).ok().map(|aw| aw.author())
                                }
                                _ => None,
                            })
                        };
                        let new_needed = candidate.needed_day_keys(now);
                        let next_rev = inner.ask.revision.saturating_add(1);
                        let (plain, snapshot_seq) = runtime.snapshot_plain_locked(
                            &mut inner,
                            mono,
                            Some(AskSnapshotOverride {
                                bytes: &after_bytes,
                                revision: next_rev,
                                needed_day_keys: &new_needed,
                                signer_day,
                                now_secs: now,
                            }),
                        );
                        Prep::Commit {
                            start_mutation_seq,
                            now_secs: now,
                            candidate: Box::new(candidate),
                            actions: if outcome.dropped.is_some() {
                                Vec::new()
                            } else {
                                outcome.actions
                            },
                            signer_day,
                            plain: Box::new(plain),
                            snapshot_seq,
                        }
                    }
                }
            };

            match prep {
                Prep::Skip => {
                    drop(write_turn);
                    return;
                }
                Prep::RetryAfter(until) => {
                    runtime
                        .inner
                        .lock()
                        .unwrap()
                        .ask
                        .spreader
                        .note_retryable(&item.id, until);
                    drop(write_turn);
                    return;
                }
                Prep::ResendOnly(resends) => {
                    drop(write_turn);
                    let mut sends = Vec::new();
                    {
                        let mut inner = runtime.inner.lock().unwrap();
                        for wire in resends {
                            sends.extend(inner.ask.spreader.reoffer_own_rate_limited(&wire, clock));
                        }
                    }
                    self.nearby_ask_send_frames(runtime, sends);
                    return;
                }
                Prep::Commit {
                    start_mutation_seq,
                    now_secs,
                    candidate,
                    actions,
                    signer_day,
                    plain,
                    snapshot_seq,
                } => {
                    // Write on a blocking worker WITHOUT holding `inner` lock!
                    let written = runtime
                        .write_plain_with_turn(write_turn, self.identity.clone(), *plain)
                        .await;
                    if written.is_err() {
                        let mut inner = runtime.inner.lock().unwrap();
                        inner.last_fail_ms = mono;
                        inner.fail_count = inner.fail_count.saturating_add(1);
                        let backoff = (1_000u64 << inner.fail_count.min(5)).min(30_000);
                        inner
                            .ask
                            .spreader
                            .note_retryable(&item.id, mono.saturating_add(backoff));
                        return;
                    }
                    // Disk write succeeded! Swap in under brief lock if no concurrent user mutation.
                    let commit_effects = {
                        let mut inner = runtime.inner.lock().unwrap();
                        if inner.ask.mutation_seq != start_mutation_seq {
                            None
                        } else {
                            inner.ask.state = *candidate;
                            if let Some(signer) = signer_day {
                                inner.days.mark_used(&signer, now_secs);
                            }
                            inner.sync_needed_day_keys(now_secs);
                            inner.ask.authoritative = true;
                            inner.ask.record_stranger_write(mono);
                            inner.fail_count = 0;
                            inner.dirty_seq = inner.dirty_seq.max(snapshot_seq);
                            inner.saved_seq = inner.saved_seq.max(snapshot_seq);
                            if inner.dirty_seq == snapshot_seq {
                                inner.dirty = false;
                            }
                            inner.ask.revision = inner.ask.revision.saturating_add(1);
                            inner.ask.mutation_seq = inner.ask.mutation_seq.saturating_add(1);
                            let revision = inner.ask.revision;
                            inner.ask.spreader.note_delivered(&item.id);

                            let rows = inner.ask.state.rows(now_secs, &[]);
                            let mut sends = Vec::new();
                            let mut received_events = Vec::new();
                            let mut completed_events: Vec<(
                                [u8; REQUEST_NUMBER_BYTES],
                                ContactCard,
                                String,
                                String,
                            )> = Vec::new();

                            for action in actions {
                                match action {
                                    AskAction::Send(wire_bytes) => {
                                        sends.extend(inner.ask.spreader.insert_own(
                                            &wire_bytes,
                                            clock,
                                            false,
                                        ));
                                    }
                                    AskAction::IncomingRequest {
                                        peer_day,
                                        peer_name,
                                    } => {
                                        if let Some(row) = rows.iter().rev().find(|r| {
                                            r.peer_day == peer_day && r.state == RowState::Waiting
                                        }) {
                                            received_events.push((
                                                row.row_id,
                                                peer_name,
                                                author_signs(&peer_day),
                                            ));
                                        }
                                    }
                                    AskAction::Completed {
                                        peer_day,
                                        peer_card,
                                    } => {
                                        if let Some(row) = rows.iter().rev().find(|r| {
                                            r.peer_day == peer_day && r.state == RowState::Agreed
                                        }) {
                                            completed_events.push((
                                                row.row_id,
                                                peer_card,
                                                row.name.clone(),
                                                author_signs(&row.peer_day),
                                            ));
                                        }
                                    }
                                }
                            }
                            Some((revision, sends, received_events, completed_events))
                        }
                    };

                    if let Some((revision, sends, received_events, completed_events)) =
                        commit_effects
                    {
                        for (row_id, card, name, signs) in completed_events {
                            // A full contact list: the row says `no_room` and the tick
                            // pins it, with this event, once there is a place.
                            if self.add_contact(card.key).is_ok() {
                                self.emit(
                                    "nearby_ask_agreed",
                                    agreed_event_details(row_id, &card, &name, &signs),
                                );
                            }
                        }
                        for (row_id, name, signs) in received_events {
                            self.emit(
                                "nearby_ask_received",
                                json!({
                                    "id": hex::encode(row_id),
                                    "name": name,
                                    "signs": signs,
                                }),
                            );
                        }
                        self.nearby_ask_send_frames(runtime, sends);
                        self.emit("nearby_asks_changed", json!({"revision": revision}));
                        return;
                    }
                    // Concurrent user mutation happened during write; loop and re-evaluate.
                }
            }
        }
        // Exhausted retries under heavy concurrent user commands: retry on tick.
        let mono = runtime.mono_ms();
        runtime
            .inner
            .lock()
            .unwrap()
            .ask
            .spreader
            .note_retryable(&item.id, mono.saturating_add(ASK_RETRY_SPACING_MS));
    }

    // ---- Owner commands (`docs/ask-to-chat-contract.md`) ---------------------------------

    pub(super) async fn nearby_ask(&self, author: &str) -> Result<Value> {
        let runtime = self.nearby_arc()?;
        let clock = runtime.clock();
        let Some(now) = clock.wall_secs else {
            return Err(err("nearby_clock"));
        };
        let peer_day: PublicKey = author.parse().map_err(|_| err("nearby_ask_unknown"))?;
        let offset = self.nearby_offset();

        let (wire, row_id, state_str, revision, wanted) = {
            let mut inner = runtime.inner.lock().unwrap();
            let inner = &mut *inner;
            inner.maybe_restore_delayed(&self.identity, now, clock.mono_ms, offset);
            if inner.days.is_own_author(&peer_day) {
                return Err(err("nearby_ask_own"));
            }
            if inner.ask.state.is_blocked_day(&peer_day)
                || inner.blocked.contains_key(&peer_day.to_string())
            {
                return Err(err("nearby_ask_blocked"));
            }
            if !inner.ask.state.asks_enabled() {
                return Err(err("nearby_ask_off"));
            }
            if self.nearby_contacts_full() {
                return Err(err("nearby_ask_contacts_full"));
            }
            if inner.days.suggested_name().is_none() {
                return Err(err("nearby_no_name"));
            }
            if inner
                .days
                .suggested_name()
                .is_some_and(nearby_name_fakes_signs)
            {
                return Err(err("nearby_bad_name"));
            }

            // If there is already a waiting incoming request from `peer_day` (even under
            // yesterday's retained day key), tapping Ask acts as Yes on that row.
            let waiting_row = inner
                .ask
                .state
                .rows(now, &[])
                .into_iter()
                .find(|r| r.peer_day == peer_day && r.state == RowState::Waiting);

            let (wire, signer_day_key, row_id, state_str) = if let Some(waiting) = waiting_row {
                let wire = {
                    let ids = inner.days.retained_identities();
                    inner
                        .ask
                        .state
                        .answer_yes_by_row(now, &ids, &waiting.row_id)
                        .map_err(map_ask_error)?
                };
                (wire, waiting.my_day, waiting.row_id, "yes_sent")
            } else {
                // A day key is made or changed only by an ask that goes out: work on
                // a copy and keep it only when the ask is accepted.
                inner.sync_needed_day_keys(now);
                let needed = inner.ask.needed_day_keys(now);
                let mut days =
                    DayIdentityManager::restore(&inner.days.export(), Some(now), &needed)
                        .map_err(|_| err("nearby_clock"))?;
                days.set_needed_day_keys(&needed);
                days.accept_rules(RULES_VERSION);
                let (my_day_key, rotated) = {
                    let (key, rotated) = days
                        .ensure_key(now, |_| offset)
                        .map_err(|_| err("nearby_clock"))?;
                    (key.public_key(), rotated)
                };
                let wire = {
                    let ids = days.retained_identities();
                    let my_identity = ids
                        .iter()
                        .find(|(pk, _)| *pk == my_day_key)
                        .map(|(_, id)| *id)
                        .ok_or_else(|| err("nearby_clock"))?;
                    inner
                        .ask
                        .state
                        .begin_ask(now, my_identity, peer_day)
                        .map_err(map_ask_error)?
                };
                inner.days = days;
                if rotated {
                    inner.name_day_changed = true;
                }
                inner.days_authoritative = true;
                inner.day_signs_seen = Some(author_signs(&my_day_key));
                let row = inner
                    .ask
                    .state
                    .rows(now, &[])
                    .into_iter()
                    .rev()
                    .find(|r| r.peer_day == peer_day && r.my_day == my_day_key)
                    .ok_or_else(|| err("nearby_ask_wrong_state"))?;
                (wire, my_day_key, row.row_id, row_state_str(row.state))
            };

            inner.days.mark_used(&signer_day_key, now);
            inner.sync_needed_day_keys(now);
            inner.ask.authoritative = true;
            inner.ask.revision = inner.ask.revision.saturating_add(1);
            inner.ask.mutation_seq = inner.ask.mutation_seq.saturating_add(1);
            inner.mark_dirty();
            (wire, row_id, state_str, inner.ask.revision, inner.dirty_seq)
        };

        // Person's action saved at once BEFORE sending over the network.
        if runtime.save_own_now(self.identity.clone()).await.is_err() {
            runtime
                .inner
                .lock()
                .unwrap()
                .ask
                .offer_once_saved(wanted, wire);
            return Err(err("nearby_not_saved"));
        }

        let sends =
            runtime
                .inner
                .lock()
                .unwrap()
                .ask
                .spreader
                .insert_own(&wire, runtime.clock(), false);
        self.nearby_ask_send_frames(&runtime, sends);
        self.emit("nearby_asks_changed", json!({"revision": revision}));
        Ok(json!({
            "id": hex::encode(row_id),
            "state": state_str,
        }))
    }

    pub(super) fn nearby_asks(&self) -> Result<Value> {
        let runtime = self.nearby_runtime()?;
        let clock = runtime.clock();
        let (pinned, full): (HashSet<NodeId>, bool) = {
            let contacts = self.contacts.read().unwrap();
            (
                contacts.keys().copied().collect(),
                contacts.len() >= MAX_CONTACTS,
            )
        };
        let inner = runtime.inner.lock().unwrap();
        let Some(now) = clock.wall_secs else {
            return Ok(json!({
                "asks": [],
                "waiting": 0,
                "revision": inner.ask.revision,
            }));
        };
        let ended_days = inner.ask.ended_peer_days(now);
        let mut rows = inner.ask.state.rows(now, &ended_days);
        // Newest first (preserve reverse creation order for ties).
        rows.reverse();
        rows.sort_by_key(|r| Reverse(r.asked_at_secs));
        let waiting = rows.iter().filter(|r| r.state == RowState::Waiting).count();
        // Contract: newest first, at most 20 rows plus every ended row.
        let mut live_shown = 0_usize;
        let asks: Vec<Value> = rows
            .iter()
            .filter_map(|row| {
                let ended = matches!(
                    row.state,
                    RowState::NotNow | RowState::NoAnswer | RowState::Expired
                );
                if !ended {
                    if live_shown >= 20 {
                        return None;
                    }
                    live_shown += 1;
                }
                let no_room = full
                    && !row.contact_saved
                    && row
                        .peer_card
                        .as_ref()
                        .is_some_and(|c| !pinned.contains(&c.key.node_id()));
                Some(row_to_json(row, no_room))
            })
            .collect();
        Ok(json!({
            "asks": asks,
            "waiting": waiting,
            "revision": inner.ask.revision,
        }))
    }

    pub(super) async fn nearby_ask_answer(
        &self,
        id: &str,
        answer: NearbyAskAnswerKind,
    ) -> Result<Value> {
        let runtime = self.nearby_arc()?;
        let clock = runtime.clock();
        let Some(now) = clock.wall_secs else {
            return Err(err("nearby_clock"));
        };
        let row_id = parse_row_id(id)?;
        let offset = self.nearby_offset();

        let (wire_opt, state_str, revision, wanted) = {
            let mut inner = runtime.inner.lock().unwrap();
            let inner = &mut *inner;
            inner.maybe_restore_delayed(&self.identity, now, clock.mono_ms, offset);
            let target_row = inner
                .ask
                .state
                .rows(now, &[])
                .into_iter()
                .find(|r| r.row_id == row_id)
                .ok_or_else(|| err("nearby_ask_not_found"))?;

            let (wire_opt, state_str) = match answer {
                NearbyAskAnswerKind::Yes => {
                    if self.nearby_contacts_full() {
                        return Err(err("nearby_ask_contacts_full"));
                    }
                    let wire = {
                        let ids = inner.days.retained_identities();
                        inner
                            .ask
                            .state
                            .answer_yes_by_row(now, &ids, &row_id)
                            .map_err(map_ask_error)?
                    };
                    inner.days.mark_used(&target_row.my_day, now);
                    (Some(wire), "yes_sent")
                }
                NearbyAskAnswerKind::NotNow => {
                    inner
                        .ask
                        .state
                        .answer_not_now(now, &row_id)
                        .map_err(map_ask_error)?;
                    (None, "not_now")
                }
            };
            inner.sync_needed_day_keys(now);
            inner.ask.revision = inner.ask.revision.saturating_add(1);
            inner.ask.mutation_seq = inner.ask.mutation_seq.saturating_add(1);
            inner.mark_dirty();
            (wire_opt, state_str, inner.ask.revision, inner.dirty_seq)
        };

        if runtime.save_own_now(self.identity.clone()).await.is_err() {
            if let Some(wire) = wire_opt {
                runtime
                    .inner
                    .lock()
                    .unwrap()
                    .ask
                    .offer_once_saved(wanted, wire);
            }
            return Err(err("nearby_not_saved"));
        }

        if let Some(wire) = wire_opt {
            let sends = runtime.inner.lock().unwrap().ask.spreader.insert_own(
                &wire,
                runtime.clock(),
                false,
            );
            self.nearby_ask_send_frames(&runtime, sends);
        }
        self.emit("nearby_asks_changed", json!({"revision": revision}));
        Ok(json!({"state": state_str}))
    }

    pub(super) async fn nearby_ask_saved(&self, id: &str) -> Result<Value> {
        let runtime = self.nearby_arc()?;
        let clock = runtime.clock();
        let Some(now) = clock.wall_secs else {
            return Err(err("nearby_clock"));
        };
        let row_id = parse_row_id(id)?;
        let offset = self.nearby_offset();

        let (revision, retries) = {
            let mut inner = runtime.inner.lock().unwrap();
            inner.maybe_restore_delayed(&self.identity, now, clock.mono_ms, offset);
            let unpinned = inner
                .ask
                .state
                .rows(now, &[])
                .into_iter()
                .find(|r| r.row_id == row_id)
                .and_then(|r| r.peer_card)
                .is_some_and(|c| !self.contacts.read().unwrap().contains_key(&c.key.node_id()));
            if unpinned && self.nearby_contacts_full() {
                return Err(err("nearby_ask_contacts_full"));
            }
            inner
                .ask
                .state
                .confirm_card_saved(now, &row_id)
                .map_err(map_ask_error)?;
            inner.sync_needed_day_keys(now);
            inner.ask.revision = inner.ask.revision.saturating_add(1);
            inner.ask.mutation_seq = inner.ask.mutation_seq.saturating_add(1);
            inner.mark_dirty();
            inner.ask.spreader.wake_retries();
            let retries = inner.ask.spreader.due_retries(clock.mono_ms);
            (inner.ask.revision, retries)
        };

        runtime
            .save_own_now(self.identity.clone())
            .await
            .map_err(|_| err("nearby_not_saved"))?;
        self.emit("nearby_asks_changed", json!({"revision": revision}));
        runtime.submit_ask_commits(retries);
        Ok(json!({}))
    }

    pub(super) async fn nearby_ask_dismiss(&self, id: &str) -> Result<Value> {
        let runtime = self.nearby_arc()?;
        let clock = runtime.clock();
        let Some(now) = clock.wall_secs else {
            return Err(err("nearby_clock"));
        };
        let row_id = parse_row_id(id)?;
        let offset = self.nearby_offset();

        let revision = {
            let mut inner = runtime.inner.lock().unwrap();
            inner.maybe_restore_delayed(&self.identity, now, clock.mono_ms, offset);
            inner
                .ask
                .state
                .dismiss(now, &row_id)
                .map_err(map_ask_error)?;
            inner.sync_needed_day_keys(now);
            inner.ask.prune_ended_own_wires(now);
            inner.ask.revision = inner.ask.revision.saturating_add(1);
            inner.ask.mutation_seq = inner.ask.mutation_seq.saturating_add(1);
            inner.mark_dirty();
            inner.ask.revision
        };

        runtime
            .save_own_now(self.identity.clone())
            .await
            .map_err(|_| err("nearby_not_saved"))?;
        self.emit("nearby_asks_changed", json!({"revision": revision}));
        Ok(json!({}))
    }

    pub(super) fn nearby_ask_report_text(&self, id: &str) -> Result<Value> {
        let runtime = self.nearby_runtime()?;
        let clock = runtime.clock();
        let Some(now) = clock.wall_secs else {
            return Err(err("nearby_clock"));
        };
        let row_id = parse_row_id(id)?;
        let inner = runtime.inner.lock().unwrap();
        let row = inner
            .ask
            .state
            .rows(now, &[])
            .into_iter()
            .find(|r| r.row_id == row_id)
            .ok_or_else(|| err("nearby_ask_not_found"))?;
        if row.direction != RowDirection::In {
            return Err(err("nearby_ask_wrong_state"));
        }
        Ok(json!({
            "name": row.name,
            "signs": author_signs(&row.peer_day),
            "asked_at_ms": row.asked_at_secs.saturating_mul(1000),
        }))
    }

    pub(super) async fn nearby_set_asks_allowed(&self, on: bool) -> Result<Value> {
        let runtime = self.nearby_arc()?;
        let clock = runtime.clock();
        let Some(now) = clock.wall_secs else {
            return Err(err("nearby_clock"));
        };
        let offset = self.nearby_offset();

        let revision = {
            let mut inner = runtime.inner.lock().unwrap();
            inner.maybe_restore_delayed(&self.identity, now, clock.mono_ms, offset);
            inner.ask.state.set_asks_enabled(on, now);
            inner.sync_needed_day_keys(now);
            if !on {
                inner.ask.prune_ended_own_wires(now);
            }
            inner.ask.revision = inner.ask.revision.saturating_add(1);
            inner.ask.mutation_seq = inner.ask.mutation_seq.saturating_add(1);
            inner.mark_dirty();
            inner.ask.revision
        };

        runtime
            .save_own_now(self.identity.clone())
            .await
            .map_err(|_| err("nearby_not_saved"))?;
        self.emit("nearby_asks_changed", json!({"revision": revision}));
        Ok(json!({"on": on}))
    }

    /// Helper used by `nearby.rs` `nearby_block_saved`: blocks on both lists, removes
    /// that author's active ask rows, and in a full list (1024) makes room only from
    /// blocks of authors long not heard from. Both lists stay one list: every change
    /// goes through this function and `sync_ask_blocks`.
    pub(super) fn nearby_block_apply(
        &self,
        runtime: &NearbyRuntime,
        key: PublicKey,
        block: bool,
    ) -> Result<Option<u64>> {
        let clock = runtime.clock();
        let author_hex = key.to_string();
        let mut inner = runtime.inner.lock().unwrap();
        let now = clock.wall_secs.unwrap_or(0);
        inner.sync_ask_blocks(now);
        let mut revision_bump = None;
        if block {
            let old_order = inner.blocked.get(&author_hex).map(|b| b.order);
            if old_order.is_none() && inner.blocked.len() >= pathweft_core::nearby_ask::MAX_BLOCKED
            {
                let need = inner.blocked.len() - pathweft_core::nearby_ask::MAX_BLOCKED + 1;
                let mut quiet: Vec<(u64, String)> = inner
                    .blocked
                    .iter()
                    .filter(|(_, b)| b.quiet_secs > QUIET_BEFORE_ROOM_SECS)
                    .map(|(hex, b)| (b.order, hex.clone()))
                    .collect();
                if quiet.len() < need {
                    return Err(map_ask_error(AskError::BlockListFull));
                }
                quiet.sort_unstable();
                for (_, hex) in quiet.into_iter().take(need) {
                    inner.blocked.remove(&hex);
                    if let Ok(old) = hex.parse::<PublicKey>() {
                        inner.ask.state.unblock(&old);
                    }
                }
            }
            let before_count = inner.ask.state.rows(now, &[]).len();
            inner.ask.state.block(key, now).map_err(map_ask_error)?;
            let after_count = inner.ask.state.rows(now, &[]).len();
            let (name, signs) = match inner
                .spread
                .visible_messages()
                .iter()
                .rev()
                .find(|m| m.author() == key)
            {
                Some(m) => (Some(m.name().to_owned()), Some(m.author_signs())),
                None => inner
                    .blocked
                    .get(&author_hex)
                    .map(|b| (b.name.clone(), b.signs.clone()))
                    .unwrap_or((None, None)),
            };
            let order = old_order.unwrap_or_else(|| {
                inner
                    .blocked
                    .values()
                    .map(|b| b.order)
                    .max()
                    .map_or(0, |order| order.saturating_add(1))
            });
            inner.blocked.insert(
                author_hex,
                BlockedAuthor {
                    author: key.to_string(),
                    name,
                    signs,
                    order,
                    quiet_secs: 0,
                },
            );
            if before_count != after_count {
                inner.sync_needed_day_keys(now);
                inner.ask.prune_ended_own_wires(now);
                inner.ask.revision = inner.ask.revision.saturating_add(1);
                revision_bump = Some(inner.ask.revision);
            }
        } else {
            inner.ask.state.unblock(&key);
            inner.blocked.remove(&author_hex);
        }
        inner.sync_ask_blocks(now);
        inner.ask.mutation_seq = inner.ask.mutation_seq.saturating_add(1);
        inner.mark_dirty();
        Ok(revision_bump)
    }
}
