//! One serializable schedule per durable outbox item. Times are Unix seconds.
use super::journal::{Store, digest};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone)]
pub struct RelaySelectionPolicy {
    pub custom_only: bool,
    pub custom: BTreeSet<String>,
    pub defaults: BTreeSet<String>,
}
impl RelaySelectionPolicy {
    pub fn select(&self, recipient: &[String]) -> Vec<String> {
        recipient
            .iter()
            .filter(|r| {
                self.custom.contains(*r) || (!self.custom_only && self.defaults.contains(*r))
            })
            .cloned()
            .collect()
    }
}
#[derive(Serialize, Deserialize, Default, Clone)]
struct Replica {
    failures: usize,
    next: u64,
    accepted: bool,
    blocked: bool,
    #[serde(default)]
    oversized: bool,
    outstanding: Option<(String, u64)>,
}
#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Schedule {
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    redelivery: Option<u64>,
    #[serde(default)]
    cancelled: bool,
    generation: u64,
    expires: u64,
    replicas: BTreeMap<String, Replica>,
    delivered: bool,
    query: Option<u64>,
    step: usize,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    Pending,
    WaitingForRecipient,
    Delivered,
    Expired,
    NeedsExchange,
}
pub enum Outcome {
    Deferred,
    Accepted,
    Transient { retry_after: u64 },
    Permanent,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Probe {
    Query,
    QueryAndRedeliver,
}
impl Schedule {
    /// Keys are distinct owner-approved operator IDs, in preference order.
    /// Operators this schedule publishes to.
    pub fn operators(&self) -> Vec<String> {
        self.replicas.keys().cloned().collect()
    }
    pub fn new(operators: impl IntoIterator<Item = String>, generation: u64, expires: u64) -> Self {
        let mut s = Self {
            generation,
            expires,
            ..Default::default()
        };
        for op in operators {
            s.replicas.entry(op).or_default();
            if s.replicas.len() == 3 {
                break;
            }
        }
        s
    }
    pub async fn persist(&mut self, store: &Store, item: [u8; 16]) -> Result<()> {
        let mut snapshot = self.clone();
        store
            .update(digest(&("retry", item))?, move |s: &mut Self| {
                ensure!(
                    s.generation <= snapshot.generation && s.revision == snapshot.revision,
                    "stale"
                );
                ensure!(!s.delivered && !s.cancelled, "terminal");
                snapshot.revision = s
                    .revision
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("revision"))?;
                *s = snapshot;
                Ok(s.revision)
            })
            .await
            .map(|revision| self.revision = revision)
    }
    pub async fn restore(store: &Store, item: [u8; 16]) -> Result<Self> {
        store
            .update(digest(&("retry", item))?, |s: &mut Self| Ok(s.clone()))
            .await
    }
    pub(super) fn oversized(&mut self, op: &str) {
        if let Some(r) = self.replicas.get_mut(op) {
            r.blocked = true;
            r.oversized = true;
        }
    }
    pub(super) fn size_failure(&self) -> bool {
        !self.replicas.is_empty() && self.replicas.values().all(|r| r.oversized)
    }
    pub(super) fn complete(&self) -> bool {
        self.accepted() > 0 && self.accepted() >= self.replicas.len().min(2)
    }
    pub(super) fn any_accepted(&self) -> bool {
        self.accepted() > 0
    }
    fn accepted(&self) -> usize {
        self.replicas.values().filter(|r| r.accepted).count()
    }
    pub fn status(&self, now: u64) -> Status {
        if self.delivered {
            Status::Delivered
        } else if now >= self.expires {
            Status::Expired
        } else if self.accepted() > 0 {
            Status::WaitingForRecipient
        } else if self.replicas.values().all(|r| r.blocked) {
            Status::NeedsExchange
        } else {
            Status::Pending
        }
    }
    /// Test only: the schedule's state for the bridge diagnostics, with no ids.
    #[cfg(any(test, feature = "test-support"))]
    pub fn diagnostics(&self, now: u64) -> serde_json::Value {
        let host = |url: &str| {
            url.split("://")
                .nth(1)
                .unwrap_or(url)
                .split('/')
                .next()
                .unwrap_or(url)
                .to_string()
        };
        let replicas = self
            .replicas
            .iter()
            .map(|(url, replica)| {
                serde_json::json!({
                    "host": host(url),
                    "accepted": replica.accepted,
                    "blocked": replica.blocked,
                    "failures": replica.failures,
                    "until_next": replica.next.saturating_sub(now),
                    "outstanding": replica.outstanding.is_some(),
                })
            })
            .collect::<Vec<_>>();
        serde_json::json!({
            "status": format!("{:?}", self.status(now)),
            "replicas": replicas,
            "query_in": self.query.map(|query| query.saturating_sub(now)),
            "redelivery_in": self.redelivery.map(|at| at.saturating_sub(now)),
            "delivered": self.delivered,
            "cancelled": self.cancelled,
        })
    }
    /// Call only after the authoritative outbox checks the expected source and message.
    pub fn authenticated_receipt(&mut self) {
        if self.cancelled {
            return;
        }
        self.delivered = true;
        self.redelivery = None;
        self.query = None;
        self.replicas.clear()
    }
    pub fn cancel(&mut self) {
        if self.delivered {
            return;
        }
        self.cancelled = true;
        self.redelivery = None;
        self.expires = 0;
        self.replicas.clear();
        self.query = None
    }
    pub fn due(&self, now: u64) -> Vec<String> {
        if now >= self.expires || self.accepted() >= self.replicas.len().min(2) {
            return vec![];
        }
        self.replicas
            .iter()
            .filter(|(_, r)| !r.accepted && !r.blocked && now >= r.next && r.outstanding.is_none())
            .map(|(k, _)| k.clone())
            .collect()
    }
    /// Host rechecks outbox eligibility and local preference immediately before this call.
    pub fn begin(
        &mut self,
        op: &str,
        id: String,
        generation: u64,
        now: u64,
        eligible: bool,
    ) -> Result<()> {
        ensure!(
            eligible && generation == self.generation && self.due(now).iter().any(|x| x == op),
            "stale"
        );
        ensure!(
            !self
                .replicas
                .values()
                .any(|r| r.outstanding.as_ref().is_some_and(|v| v.0 == id)),
            "reuse"
        );
        self.replicas.get_mut(op).unwrap().outstanding = Some((id, now.saturating_add(15)));
        Ok(())
    }
    pub fn result(
        &mut self,
        op: &str,
        id: &str,
        generation: u64,
        now: u64,
        outcome: Outcome,
        jitter: i8,
    ) {
        if now >= self.expires || generation != self.generation {
            return;
        }
        let Some(r) = self.replicas.get_mut(op) else {
            return;
        };
        let Some((expected, deadline)) = &r.outstanding else {
            return;
        };
        if id != expected {
            return;
        }
        let late = now >= *deadline;
        r.outstanding = None;
        // A Deferred attempt made no relay reply to distrust: it is a local
        // decision, so a late one still counts no failure.
        match if late && !matches!(outcome, Outcome::Deferred) {
            Outcome::Transient { retry_after: 0 }
        } else {
            outcome
        } {
            Outcome::Accepted => {
                r.accepted = true;
                self.query.get_or_insert(now.saturating_add(1800));
            }
            Outcome::Deferred => r.next = now.saturating_add(1),
            Outcome::Permanent => r.blocked = true,
            Outcome::Transient { retry_after } if retry_after > 0 => {
                r.next = now.saturating_add(retry_after);
            }
            Outcome::Transient { retry_after } => {
                let base = [30, 120, 600, 1800, 7200, 21600][r.failures.min(5)];
                let delay = base * (100 + i64::from(jitter.clamp(-20, 20))) / 100;
                r.failures = r.failures.saturating_add(1);
                r.next = now.saturating_add(retry_after.max(delay as u64));
            }
        }
    }
    /// A local failure (history or disk) after `begin` and before the write: no replica is blamed
    /// or counted, and the late-reply rule does not apply. Every replica still owed waits until
    /// `until`, so one failing copy does not dial its other relays in the meantime.
    pub fn local_failure(&mut self, op: &str, id: &str, generation: u64, until: u64) {
        if generation != self.generation {
            return;
        }
        if let Some(r) = self.replicas.get_mut(op)
            && r.outstanding
                .as_ref()
                .is_some_and(|(expected, _)| expected == id)
        {
            r.outstanding = None;
        }
        for r in self.replicas.values_mut() {
            if !r.accepted && !r.blocked && r.outstanding.is_none() {
                r.next = r.next.max(until);
            }
        }
    }
    pub fn timeouts(&mut self, now: u64, jitter: i8) {
        for (op, r) in self.replicas.clone() {
            if let Some((id, t)) = r.outstanding
                && now >= t
            {
                self.result(
                    &op,
                    &id,
                    self.generation,
                    now,
                    Outcome::Transient { retry_after: 0 },
                    jitter,
                )
            }
        }
    }
    pub fn probe(&mut self, now: u64) -> Option<Probe> {
        if now < self.query? || now >= self.expires {
            return None;
        }
        // Each unanswered query makes redelivery eligible at the next
        // interval. Coalesce both actions into one wakeup after an outage.
        let retry = self.redelivery.is_some_and(|deadline| now >= deadline);
        let next = now.saturating_add(if self.step == 0 { 7200 } else { 21600 });
        self.step = self.step.saturating_add(1);
        self.query = Some(next);
        self.redelivery = Some(next);
        Some(if retry {
            Probe::QueryAndRedeliver
        } else {
            Probe::Query
        })
    }
}

#[cfg(test)]
mod local_failure_tests {
    use super::*;

    #[test]
    fn a_local_failure_holds_every_replica_and_blames_none() {
        let ops = ["a", "b", "c"].map(String::from);
        let mut s = Schedule::new(ops.clone(), 1, 10_000);
        assert_eq!(s.due(100).len(), 3);
        s.begin("a", "e1".into(), 1, 100, true).unwrap();
        // Past the 15 s reply deadline: a relay result would be rewritten as a late failure.
        s.local_failure("a", "e1", 1, 200);
        assert!(s.due(199).is_empty());
        assert_eq!(s.due(200).len(), 3);
        assert!(
            s.replicas
                .values()
                .all(|r| r.failures == 0 && r.outstanding.is_none())
        );
        // A stale generation changes nothing.
        s.local_failure("a", "e1", 2, 9_000);
        assert_eq!(s.due(200).len(), 3);
    }

    #[test]
    fn a_late_deferred_attempt_counts_no_failure() {
        let mut s = Schedule::new(["a".into()], 1, 10_000);
        s.begin("a", "e1".into(), 1, 100, true).unwrap();
        // Past the 15 s reply deadline. Deferred is a local decision, not a
        // relay reply, so it must not become a 30 s failure.
        s.result("a", "e1", 1, 200, Outcome::Deferred, 0);
        assert_eq!(s.replicas["a"].failures, 0);
        assert_eq!(s.due(201), ["a"]);
        assert_eq!(s.due(229), ["a"]);
    }
}
