//! Per-packet durable publication state. Only encrypted envelopes and timers
//! go to disk. Control owners resubmit the same id and body after restart.
use super::{
    connector::{DirectConnector, RelayConnector},
    core_adapter::CoreAuthSigner,
    relay_session::{NostrSigner, Reply, Session},
    retry::{Outcome, Schedule, Status},
    service::{QueuedControl, Worker},
};
use crate::outbox::DeliveryState;
use anyhow::{Result, ensure};
use pathweft_core::{
    Envelope,
    internet::{carrier, nip59, records::Body},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;
use zeroize::Zeroizing;

pub struct Target {
    pub relays: Vec<String>,
    pub recipient: [u8; 32],
    pub signer: Zeroizing<[u8; 32]>,
}
pub struct Control {
    pub id: Uuid,
    pub target: Target,
    pub body: Body,
    pub expires: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageStatus {
    Pending,
    WaitingForRecipient,
    Delivered,
    SizeFailure,
    NoRelayAvailable,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Book {
    generation: u64,
    schedules: BTreeMap<Uuid, (Schedule, u64)>,
    probes: BTreeMap<Uuid, (Uuid, Envelope, u64)>,
}
impl Book {
    fn finish_control(
        &self,
        id: Uuid,
        result: &Result<MessageStatus>,
        receipt: Option<&tokio::sync::watch::Sender<bool>>,
    ) -> bool {
        // A failed save can leave a complete schedule in memory only.
        // WaitingForRecipient alone can mean just one of two replicas.
        if result.is_err() || !self.schedules.get(&id).is_some_and(|s| s.0.complete()) {
            return false;
        }
        if let Some(tx) = receipt {
            tx.send_replace(true);
        }
        true
    }

    // The socket window rotates. Only changes to the approved destinations
    // should replace a schedule. publish skips operators outside this window.
    fn schedule(
        &mut self,
        id: Uuid,
        policy: &super::retry::RelaySelectionPolicy,
        urls: &[String],
        generation: u64,
        expires: u64,
    ) -> &mut Schedule {
        let ops = policy.select(urls);
        let fresh = Schedule::new(ops, generation, expires);
        if self
            .schedules
            .get(&id)
            .is_some_and(|(s, _)| s.operators() != fresh.operators())
        {
            self.schedules.remove(&id);
        }
        let (schedule, _) = self.schedules.entry(id).or_insert_with(|| (fresh, expires));
        schedule
    }

    fn expire_schedules(&mut self, now: u64) {
        self.schedules.retain(|_, (_, expiry)| *expiry > now);
    }

    pub async fn load(w: &Worker) -> Result<Self> {
        // Keyed on the worker generation only: an authorization change (new
        // invite, contact, expiry) must not reset other messages' replica
        // timers. A schedule whose operators changed is replaced in publish.
        let generation = w.endpoint.policy.number();
        let now = w.now();
        w.endpoint
            .store
            .guarded(
                "publisher".into(),
                Some(w.endpoint.policy.clone()),
                move |b: &mut Self| {
                    if b.generation != generation {
                        *b = Self {
                            generation,
                            ..Default::default()
                        };
                    }
                    b.expire_schedules(now);
                    b.probes.retain(|_, (_, _, expiry)| *expiry > now);
                    Ok(b.clone())
                },
            )
            .await
    }
    async fn save(&self, w: &Worker) -> Result<()> {
        let next = self.clone();
        w.endpoint
            .store
            .guarded(
                "publisher".into(),
                Some(w.endpoint.policy.clone()),
                move |b: &mut Self| {
                    *b = next;
                    Ok(())
                },
            )
            .await
    }
}

impl Worker {
    fn note(&self, failed: bool) {
        if failed {
            self.failures
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}
fn jitter() -> i8 {
    (Uuid::new_v4().as_bytes()[0] % 41) as i8 - 20
}
struct Publication<'a> {
    id: Uuid,
    target: &'a Target,
    body: Body,
    expires: u64,
    guard: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl Worker {
    async fn publish(&self, book: &mut Book, item: Publication<'_>) -> Result<MessageStatus> {
        let Publication {
            id,
            target,
            body,
            expires,
            guard,
        } = item;
        let generation = self.endpoint.policy.number();
        let schedule = book.schedule(id, &self.selection, &target.relays, generation, expires);
        schedule.timeouts(self.now(), jitter());
        let due = schedule.due(self.now());
        let body = Arc::new(body);
        for op in due {
            if !(guard)() || !self.endpoint.current() || self.now() >= expires {
                break;
            }
            if !target.relays.contains(&op) {
                continue;
            }
            let Some(relay) = self.relays.get(&op) else {
                continue;
            };
            let schedule = &mut book.schedules.get_mut(&id).unwrap().0;
            if schedule.complete() {
                break;
            }
            let now = self.now();
            let permit = super::service::CRYPTO.acquire().await?;
            let signer = target.signer.clone();
            let recipient = target.recipient;
            let body = body.clone();
            let gift = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                nip59::wrap(&signer, &recipient, &body, now)
            })
            .await?;
            let Ok(gift) = gift else {
                // Invalid key material is not evidence of a relay size limit.
                return Ok(MessageStatus::NoRelayAvailable);
            };
            let event = serde_json::from_str(gift.event_json()?)?;
            if relay.limits.command(&event).is_err() {
                schedule.oversized(&op);
                book.save(self).await?;
                continue;
            }
            let event_id = hex::encode(gift.id);
            let signer = CoreAuthSigner::new(target.signer.clone())?;
            // Start the replica timer when the write starts, not before the
            // crypto queue wait.
            schedule.begin(&op, event_id.clone(), generation, self.now(), true)?;
            book.save(self).await?;
            let result = tokio::time::timeout(std::time::Duration::from_secs(15), async {
                let connection = DirectConnector
                    .connect(
                        &relay.address,
                        signer.pubkey(),
                        self.endpoint.policy.clone(),
                    )
                    .await?;
                let mut session = Session::new(connection);
                session.publish_limits = relay.limits;
                let valid = guard.clone();
                let endpoint = self.endpoint.clone();
                session.write_guard = Some(Box::new(move || {
                    endpoint.current() && (endpoint.clock)() < expires && valid()
                }));
                let reply = session.publish(event, &signer, &self.input()).await?;
                Ok::<_, anyhow::Error>(match reply {
                    Reply::Accepted => Outcome::Accepted,
                    Reply::Permanent => Outcome::Permanent,
                    _ => Outcome::Transient {
                        retry_after: session.retry_after,
                    },
                })
            })
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(Outcome::Transient { retry_after: 0 });
            // Record what the relay said before honouring a guard flip, so an
            // accepted write is not repeated by the next generation's retry.
            book.schedules.get_mut(&id).unwrap().0.result(
                &op,
                &event_id,
                generation,
                self.now(),
                result,
                jitter(),
            );
            book.save(self).await?;
            if !self.endpoint.current() || !guard() {
                break;
            }
        }
        let schedule = &book.schedules[&id].0;
        Ok(match schedule.status(self.now()) {
            Status::WaitingForRecipient => MessageStatus::WaitingForRecipient,
            _ if schedule.size_failure() => MessageStatus::SizeFailure,
            Status::NeedsExchange => MessageStatus::NoRelayAvailable,
            _ => MessageStatus::Pending,
        })
    }

    pub(super) async fn outbound(
        &self,
        controls: &mut Vec<QueuedControl>,
    ) -> Result<BTreeMap<Uuid, MessageStatus>> {
        let mut book = Book::load(self).await?;
        let mut status = BTreeMap::new();
        let mut finished = vec![];
        for queued in controls.iter() {
            let control = &queued.control;
            let receipt = queued.published.clone();
            let live = move || receipt.as_ref().is_none_or(|tx| !tx.is_closed());
            if !live() {
                finished.push(control.id);
                continue;
            }
            if control.expires <= self.now() {
                continue;
            }
            // One failing item must not starve the rest of this pass.
            let Ok(body) = Body::parse(&control.body.encode()) else {
                finished.push(control.id);
                continue;
            };
            let published = self
                .publish(
                    &mut book,
                    Publication {
                        id: control.id,
                        target: &control.target,
                        body,
                        expires: control.expires,
                        guard: Arc::new(live),
                    },
                )
                .await;
            self.note(published.is_err());
            if book.finish_control(control.id, &published, queued.published.as_ref()) {
                finished.push(control.id)
            }
        }
        controls.retain(|q| q.control.expires > self.now() && !finished.contains(&q.control.id));
        finished.clear();
        for (packet, expires) in self.endpoint.replies(vec![]).await? {
            let peer = packet.destination;
            let Some(target) = self.target(peer) else {
                finished.push(packet.id);
                continue;
            };
            let node = self.endpoint.node.clone();
            let Ok(carrier) = carrier::encode_carrier(&packet) else {
                finished.push(packet.id);
                continue;
            };
            let published = self
                .publish(
                    &mut book,
                    Publication {
                        id: packet.id,
                        target: &target,
                        body: Body::Data(carrier),
                        expires,
                        guard: Arc::new(move || node.internet_peer(peer).is_some()),
                    },
                )
                .await;
            self.note(published.is_err());
            if book
                .schedules
                .get(&packet.id)
                .is_some_and(|s| s.0.complete())
            {
                finished.push(packet.id)
            }
        }
        if !finished.is_empty() {
            self.endpoint.replies(finished).await?;
        }
        let rows = self.endpoint.node.internet_rows();
        book.probes.retain(|_, (parent, _, _)| {
            rows.iter()
                .any(|r| r.packet.id == *parent && r.internet_live(self.now().saturating_mul(1000)))
        });
        for row in rows {
            let id = row.message_id();
            if row.state == DeliveryState::Delivered {
                status.insert(id, MessageStatus::Delivered);
                continue;
            }
            if !row.internet_live(self.now().saturating_mul(1000)) {
                continue;
            }
            let Some(target) = self.target(row.packet.destination) else {
                status.insert(id, MessageStatus::NoRelayAvailable);
                continue;
            };
            let endpoint = self.endpoint.clone();
            let packet = row.packet.clone();
            let guard = Arc::new(move || {
                endpoint.node.internet_peer(packet.destination).is_some()
                    && endpoint
                        .node
                        .internet_eligible(&packet, (endpoint.clock)().saturating_mul(1000))
            });
            let expires = row.lifetime().0 / 1000;
            status.insert(id, MessageStatus::Pending);
            match self.row(&mut book, &row, &target, guard, expires).await {
                Ok(state) => {
                    status.insert(id, state);
                }
                Err(_) => self.note(true),
            }
        }
        ensure!(self.endpoint.current(), "stale");
        book.save(self).await?;
        Ok(status)
    }

    /// Publish one outbox row and its receipt probes.
    async fn row(
        &self,
        book: &mut Book,
        row: &crate::outbox::Entry,
        target: &Target,
        guard: Arc<dyn Fn() -> bool + Send + Sync>,
        expires: u64,
    ) -> Result<MessageStatus> {
        let parent = row.packet.id;
        let state = self
            .publish(
                book,
                Publication {
                    id: parent,
                    target,
                    body: Body::Data(carrier::encode_carrier(&row.packet)?),
                    expires,
                    guard: guard.clone(),
                },
            )
            .await?;
        if !guard() {
            return Ok(state);
        }
        {
            if let Some(probe) = book.schedules.get_mut(&parent).unwrap().0.probe(self.now()) {
                // Supersede unacknowledged probes after a long offline
                // interval. Only this interval's recovery should run.
                book.probes.retain(|_, (owner, _, _)| *owner != parent);
                for packet in self
                    .endpoint
                    .node
                    .internet_probe(row, probe, self.now().saturating_mul(1000))
                    .await?
                {
                    book.probes.insert(packet.id, (parent, packet, expires));
                }
                book.save(self).await?;
            }
            for (_, packet, _) in book
                .probes
                .values()
                .filter(|(owner, _, _)| *owner == parent)
                .cloned()
                .collect::<Vec<_>>()
            {
                let published = self
                    .publish(
                        book,
                        Publication {
                            id: packet.id,
                            target,
                            body: Body::Data(carrier::encode_carrier(&packet)?),
                            expires,
                            guard: guard.clone(),
                        },
                    )
                    .await;
                self.note(published.is_err());
                if book
                    .schedules
                    .get(&packet.id)
                    .is_some_and(|s| s.0.complete())
                {
                    book.probes.remove(&packet.id);
                }
            }
        }
        Ok(state)
    }
}

#[test]
fn rotating_socket_windows_preserve_acceptance_and_retry_deadlines() {
    let urls = vec!["a".to_owned(), "b".to_owned()];
    let policy = super::retry::RelaySelectionPolicy {
        custom_only: true,
        custom: urls.iter().cloned().collect(),
        defaults: Default::default(),
    };
    let mut book = Book::default();
    let id = Uuid::new_v4();
    let s = book.schedule(id, &policy, &urls, 1, 5000);
    s.begin("a", "one".into(), 1, 1, true).unwrap();
    s.result("a", "one", 1, 2, Outcome::Accepted, 0);
    s.begin("b", "two".into(), 1, 3, true).unwrap();
    s.result("b", "two", 1, 4, Outcome::Transient { retry_after: 600 }, 0);
    let mut restored: Book = serde_json::from_slice(&serde_json::to_vec(&book).unwrap()).unwrap();
    let next = restored.schedule(id, &policy, &urls, 1, 5000);
    assert_eq!(next.status(181), Status::WaitingForRecipient);
    assert!(next.due(603).is_empty());
    assert_eq!(next.due(604), ["b"]);
}

#[test]
fn confirmation_requires_complete_replication() {
    let id = Uuid::new_v4();
    let mut book = Book::default();
    let (tx, rx) = tokio::sync::watch::channel(false);
    let result = Ok(MessageStatus::WaitingForRecipient);
    assert!(!book.finish_control(id, &result, Some(&tx)));
    let mut schedule = Schedule::new(["a".into(), "b".into()], 1, 100);
    schedule.begin("a", "one".into(), 1, 1, true).unwrap();
    schedule.result("a", "one", 1, 2, Outcome::Accepted, 0);
    book.schedules.insert(id, (schedule, 100));
    assert!(!book.finish_control(id, &result, Some(&tx)));
    let second = &mut book.schedules.get_mut(&id).unwrap().0;
    second.begin("b", "two".into(), 1, 3, true).unwrap();
    second.result("b", "wrong", 1, 4, Outcome::Accepted, 0);
    assert!(!book.finish_control(id, &result, Some(&tx)));
    book.schedules
        .get_mut(&id)
        .unwrap()
        .0
        .result("b", "two", 1, 5, Outcome::Accepted, 0);
    let failed = Err(anyhow::anyhow!("save failed"));
    assert!(!book.finish_control(id, &failed, Some(&tx)));
    assert!(!*rx.borrow());
    assert!(book.finish_control(id, &result, Some(&tx)));
    drop(tx);
    assert!(*rx.borrow());
}

#[test]
fn accepted_control_is_due_again_only_after_its_hour_expires() {
    let urls = vec!["a".to_owned()];
    let policy = super::retry::RelaySelectionPolicy {
        custom_only: true,
        custom: urls.iter().cloned().collect(),
        defaults: Default::default(),
    };
    let mut book = Book::default();
    let id = Uuid::new_v4();
    let mut sent = vec![];
    for now in (1..=7201).step_by(60) {
        book.expire_schedules(now);
        let s = book.schedule(id, &policy, &urls, 1, now + 3600);
        if !s.due(now).is_empty() {
            sent.push(now);
            s.begin("a", "event".into(), 1, now, true).unwrap();
            s.result("a", "event", 1, now, Outcome::Accepted, 0);
        }
    }
    assert_eq!(sent, [1, 3601, 7201]);
}
