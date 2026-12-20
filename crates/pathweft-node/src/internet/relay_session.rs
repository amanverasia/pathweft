use super::{
    FRAME,
    checkpoint::{Page, Scan},
    connector::{Connection, Socket},
    journal::{IngressDispatcher, Store, VerifiedWork, WorkJournal},
};
use anyhow::{Result, anyhow, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde::de::{self, DeserializeSeed, Visitor};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};
use tokio::time::{Instant, timeout_at};
use tokio_tungstenite::tungstenite::Message;

struct Strict(u8);
impl<'de> DeserializeSeed<'de> for Strict {
    type Value = Value;
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for Strict {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("bounded JSON")
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_seq<A: de::SeqAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
        if self.0 >= 8 {
            return Err(de::Error::custom("depth"));
        }
        let mut out = vec![];
        while let Some(v) = a.next_element_seed(Strict(self.0 + 1))? {
            out.push(v)
        }
        Ok(Value::Array(out))
    }
    fn visit_map<A: de::MapAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
        if self.0 >= 8 {
            return Err(de::Error::custom("depth"));
        }
        let mut out = serde_json::Map::new();
        while let Some(k) = a.next_key::<String>()? {
            if out.contains_key(&k) {
                return Err(de::Error::custom("duplicate"));
            }
            out.insert(k, a.next_value_seed(Strict(self.0 + 1))?);
        }
        Ok(Value::Object(out))
    }
}
pub fn parse(bytes: &[u8]) -> Result<Value> {
    ensure!(bytes.len() <= FRAME, "size");
    let mut d = serde_json::Deserializer::from_slice(bytes);
    let v = Strict(0).deserialize(&mut d)?;
    d.end()?;
    Ok(v)
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum State {
    Off,
    Paused,
    Connecting,
    Authenticating,
    CatchingUp,
    Live,
    Backoff,
    NeedsExchange,
    Degraded,
}
pub trait NostrSigner: Sync {
    /// Sign with the approved transport key for this connection only.
    fn pubkey(&self) -> [u8; 32];
    fn sign(&self, unsigned: Value) -> impl Future<Output = Result<Value>> + Send;
}
pub trait EventVerifier: Sync {
    /// Verify NIP-01/59, pin, endpoint and envelope authentication. None
    /// denotes a permanent rejection. Temporary errors abort the scan.
    fn verify(
        &self,
        event: Value,
        now: u64,
    ) -> impl Future<Output = Result<Option<VerifiedWork>>> + Send;
}
pub struct Ingress<'a, V, D> {
    pub verifier: &'a V,
    pub journal: &'a WorkJournal,
    pub dispatcher: &'a D,
    pub clock: fn() -> u64,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    Accepted,
    Permanent,
    Transient,
    End(usize),
    Refused,
    Received,
    LiveReauth,
}
struct LiveSub {
    page: Page,
    auth_epoch: u64,
}
pub struct Session {
    socket: Option<Socket>,
    policy: super::relay_pool::Generation,
    scope: [u8; 32],
    relay: String,
    state: State,
    pub publish_limits: PublishLimits,
    pub(super) write_guard: Option<Box<dyn Fn() -> bool + Send + Sync>>,
    pub(super) retry_after: u64,
    seq: u64,
    live: BTreeMap<String, LiveSub>,
    challenges: std::collections::BTreeSet<String>,
    resume: State,
    auth_id: Option<String>,
    authenticated: bool,
    auth_epoch: u64,
    retried: bool,
}
impl Session {
    pub fn new(connection: Connection) -> Self {
        let (socket, relay, scope, policy) = connection.into_parts();
        Self {
            socket: Some(socket),
            policy,
            scope,
            relay,
            state: State::Connecting,
            publish_limits: Default::default(),
            write_guard: None,
            retry_after: 0,
            seq: 0,
            live: BTreeMap::new(),
            challenges: Default::default(),
            resume: State::Connecting,
            auth_id: None,
            authenticated: false,
            auth_epoch: 0,
            retried: false,
        }
    }
    pub fn state(&self) -> State {
        self.state
    }
    pub fn pause(&mut self) {
        self.transition(State::Paused)
    }
    pub fn off(&mut self) {
        self.transition(State::Off)
    }
    pub fn reconnect(&mut self, connection: Connection) {
        *self = Self::new(connection)
    }
    fn transition(&mut self, state: State) {
        if matches!(
            state,
            State::Paused | State::Off | State::Backoff | State::NeedsExchange
        ) {
            self.socket.take();
            self.live.clear();
            self.auth_id = None;
            self.authenticated = false;
            self.auth_epoch = 0;
            self.challenges.clear();
            self.retried = false;
        }
        self.state = state;
    }
    async fn close_live(&mut self) -> Result<()> {
        let ids: Vec<String> = self.live.keys().cloned().collect();
        self.live.clear();
        for id in ids {
            self.send(&json!(["CLOSE", id]).to_string()).await?;
        }
        Ok(())
    }
    fn socket(&mut self) -> Result<&mut Socket> {
        if !self.policy.current() {
            self.pause();
        }
        self.socket.as_mut().ok_or_else(|| anyhow!("inactive"))
    }
    async fn send(&mut self, cmd: &str) -> Result<()> {
        ensure!(cmd.len() <= FRAME, "size");
        self.socket()?
            .send(Message::text(cmd.to_owned()))
            .await
            .map_err(|_| anyhow!("write"))
    }
    async fn read(&mut self, barrier: Option<&[u8]>) -> Result<Option<Value>> {
        loop {
            match self.socket()?.next().await {
                Some(Ok(Message::Text(s))) => return parse(s.as_bytes()).map(Some),
                Some(Ok(Message::Pong(data))) if barrier == Some(&data[..]) => return Ok(None),
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                _ => bail!("socket closed or invalid frame"),
            }
        }
    }
    async fn auth(&mut self, c: &str, now: u64, signer: &impl NostrSigner) -> Result<()> {
        ensure!(
            !c.is_empty()
                && c.len() <= 256
                && !c.chars().any(char::is_control)
                && self.challenges.len() < 4
                && !self.challenges.contains(c)
                && self.auth_id.is_none(),
            "challenge loop"
        );
        self.resume = self.state;
        self.transition(State::Authenticating);
        self.challenges.insert(c.into());
        self.retried = false;
        self.authenticated = false;
        let unsigned = json!({"kind":22242,"created_at":now,"tags":[["relay",self.relay],["challenge",c]],"content":""});
        ensure!(signer.pubkey() == self.scope, "signer identity");
        let signed = signer.sign(unsigned.clone()).await?;
        ensure!(signed["pubkey"] == hex::encode(self.scope), "AUTH key");
        for k in ["kind", "created_at", "tags", "content"] {
            ensure!(signed[k] == unsigned[k], "signer scope")
        }
        self.auth_id = Some(
            signed["id"]
                .as_str()
                .ok_or_else(|| anyhow!("auth id"))?
                .into(),
        );
        self.send(&json!(["AUTH", signed]).to_string()).await
    }
    fn id(&mut self) -> String {
        self.seq += 1;
        self.seq.to_string()
    }
    async fn exchange<V: EventVerifier, D: IngressDispatcher>(
        &mut self,
        op: Operation<'_>,
        signer: &impl NostrSigner,
        input: &Ingress<'_, V, D>,
    ) -> Result<Reply> {
        let duration = if matches!(op, Operation::Publish(..)) {
            15
        } else {
            30
        };
        self.socket()?;
        let result = if matches!(op, Operation::Listen) {
            self.drive(op, signer, input).await
        } else {
            timeout_at(
                Instant::now() + Duration::from_secs(duration),
                self.drive(op, signer, input),
            )
            .await
            .map_err(|_| anyhow!("deadline"))
            .and_then(|v| v)
        };
        if result.is_err() && self.state != State::NeedsExchange {
            self.transition(State::Backoff)
        }
        result
    }
    async fn drive<V: EventVerifier, D: IngressDispatcher>(
        &mut self,
        op: Operation<'_>,
        signer: &impl NostrSigner,
        input: &Ingress<'_, V, D>,
    ) -> Result<Reply> {
        let (id, cmd) = match op {
            Operation::Live(id, c, _)
            | Operation::Publish(id, c)
            | Operation::History(id, c, _) => (id, c),
            Operation::Listen | Operation::Barrier => ("", ""),
        };
        if !cmd.is_empty() {
            if matches!(op, Operation::Publish(..)) {
                ensure!(self.write_guard.as_ref().is_none_or(|f| f()), "stale");
            }
            self.send(cmd).await?
        }
        // The pong orders a fresh round trip after final history CLOSE.
        // Continue processing live events and CLOSED frames on the way.
        let mut nonce = if matches!(op, Operation::Barrier) {
            let nonce = uuid::Uuid::new_v4().into_bytes();
            self.socket()?
                .send(Message::Ping(nonce.to_vec().into()))
                .await
                .map_err(|_| anyhow!("ping"))?;
            Some(nonce)
        } else {
            None
        };
        let mut denied = false;
        let mut op_closed = false;
        let mut op_epoch = self.auth_epoch;
        let mut retried_epoch: Option<u64> = None;
        let mut live_reauth_epoch: Option<u64> = None;
        let mut live_degraded = false;
        let mut reauth_deadline: Option<Instant> = None;
        let mut count = 0;
        loop {
            let frame_res = if let Some(deadline) = reauth_deadline {
                timeout_at(deadline, self.read(nonce.as_ref().map(|n| n.as_slice())))
                    .await
                    .map_err(|_| anyhow!("deadline"))?
            } else {
                self.read(nonce.as_ref().map(|n| n.as_slice())).await
            };
            let Some(frame) = frame_res? else {
                nonce = None;
                if live_reauth_epoch.is_some() {
                    continue;
                }
                ensure!(self.auth_id.is_none(), "pending AUTH");
                return Ok(Reply::Received);
            };
            let a = frame.as_array().ok_or_else(|| anyhow!("frame"))?;
            let now = (input.clock)();
            match a.as_slice() {
                [Value::String(k), Value::String(c)] if k == "AUTH" => {
                    self.auth(c, now, signer).await?;
                    if matches!(op, Operation::Listen) && reauth_deadline.is_none() {
                        reauth_deadline = Some(Instant::now() + Duration::from_secs(30));
                    }
                }
                [
                    Value::String(k),
                    Value::String(e),
                    Value::Bool(ok),
                    Value::String(reason),
                ] if k == "OK" => {
                    if self.auth_id.as_deref() == Some(e) {
                        self.auth_id = None;
                        if !ok {
                            self.transition(State::NeedsExchange);
                            bail!("auth denied")
                        }
                        self.authenticated = true;
                        self.auth_epoch = self.auth_epoch.saturating_add(1);
                        self.transition(if live_degraded {
                            State::Degraded
                        } else {
                            self.resume
                        });
                        if live_reauth_epoch.is_none() {
                            reauth_deadline = None;
                        }
                    } else if e == id && matches!(op, Operation::Publish(..)) {
                        if *ok {
                            ensure!(!denied && self.auth_id.is_none(), "unconfirmed auth");
                            return Ok(Reply::Accepted);
                        }
                        if let Some(seconds) = reason
                            .strip_prefix("rate-limited:")
                            .and_then(|v| v.trim().strip_prefix("retry-after="))
                            .and_then(|v| v.parse().ok())
                        {
                            self.retry_after = seconds;
                        }
                        if reason.starts_with("auth-required:") {
                            if retried_epoch == Some(self.auth_epoch) {
                                bail!("auth loop");
                            }
                            denied = true
                        } else if PERMANENT.iter().any(|p| reason.starts_with(p)) {
                            return Ok(Reply::Permanent);
                        } else {
                            return Ok(Reply::Transient);
                        }
                    }
                }
                [Value::String(k), Value::String(sub), event] if k == "EVENT" => {
                    let page = match op {
                        Operation::History(_, _, p) if sub == id => {
                            count += 1;
                            p
                        }
                        Operation::Live(_, _, p) if sub == id => p,
                        _ => {
                            let Some(live_sub) = self.live.get(sub) else {
                                continue;
                            };
                            &live_sub.page
                        }
                    };
                    let Some(t) = event["created_at"].as_u64() else {
                        continue;
                    };
                    if event["kind"] != 1059
                        || t < page.since
                        || (matches!(op, Operation::History(..)) && sub == id && t > page.until)
                        || !page
                            .keys
                            .iter()
                            .any(|key| event["tags"] == json!([["p", hex::encode(key)]]))
                    {
                        continue;
                    }

                    static CRYPTO: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
                    let permit = CRYPTO.acquire().await?;
                    let verified = input.verifier.verify(event.clone(), now).await?;
                    drop(permit);
                    if let Some(w) = verified {
                        input.journal.ingest(w, now, input.dispatcher).await?;
                    }
                    if matches!(op, Operation::Listen)
                        && live_reauth_epoch.is_none()
                        && self.auth_id.is_none()
                    {
                        return Ok(Reply::Received);
                    }
                }
                [Value::String(k), Value::String(sub)] if k == "EOSE" => {
                    if sub == id && matches!(op, Operation::Live(..)) {
                        if live_reauth_epoch.is_some() {
                            self.send(&json!(["CLOSE", id]).to_string()).await?;
                            op_closed = true;
                        } else {
                            ensure!(!denied && self.auth_id.is_none(), "live unconfirmed");
                            return Ok(Reply::Received);
                        }
                    } else if sub == id && matches!(op, Operation::History(..)) {
                        if live_reauth_epoch.is_some() {
                            self.send(&json!(["CLOSE", id]).to_string()).await?;
                            op_closed = true;
                        } else {
                            ensure!(!denied && self.auth_id.is_none(), "unauthenticated");
                            self.send(&json!(["CLOSE", id]).to_string()).await?;
                            return Ok(Reply::End(count));
                        }
                    }
                }
                [Value::String(k), Value::String(sub), Value::String(reason)] if k == "CLOSED" => {
                    if let Some(live_sub) = self.live.remove(sub) {
                        if reason.starts_with("auth-required:") {
                            if matches!(op, Operation::Publish(..)) {
                                live_degraded = true;
                                if self.state == State::Live {
                                    self.transition(State::Degraded);
                                }
                            } else {
                                live_reauth_epoch =
                                    Some(live_reauth_epoch.map_or(live_sub.auth_epoch, |e| {
                                        e.max(live_sub.auth_epoch)
                                    }));
                                if matches!(op, Operation::Listen) && reauth_deadline.is_none() {
                                    reauth_deadline =
                                        Some(Instant::now() + Duration::from_secs(30));
                                }
                            }
                        } else {
                            bail!("live closed");
                        }
                    } else if sub == id
                        && matches!(op, Operation::History(..) | Operation::Live(..))
                    {
                        op_closed = true;
                        if reason.starts_with("auth-required:") {
                            if retried_epoch == Some(self.auth_epoch) {
                                bail!("auth loop");
                            }
                            denied = true
                        } else if live_reauth_epoch.is_none() {
                            // Splitting a throttled request only adds load and
                            // would teach the scan a false key limit.
                            ensure!(
                                !reason.starts_with("rate-limited:")
                                    // Relays word this differently (for example
                                    // "error: too many concurrent REQs").
                                    && !reason.contains("too many concurrent"),
                                "read rate limited"
                            );
                            return Ok(Reply::Refused);
                        }
                    }
                }
                [Value::String(k), Value::String(_)] if k == "NOTICE" => {}
                _ => bail!("protocol"),
            }
            if let Some(req_epoch) = live_reauth_epoch {
                if self.auth_id.is_none() && self.authenticated && self.auth_epoch > req_epoch {
                    if matches!(op, Operation::History(..) | Operation::Live(..)) && !op_closed {
                        self.send(&json!(["CLOSE", id]).to_string()).await?;
                    }
                    return Ok(Reply::LiveReauth);
                }
                continue;
            }
            if denied {
                if retried_epoch == Some(self.auth_epoch) {
                    bail!("auth loop");
                }
                if self.auth_id.is_none() && self.authenticated && self.auth_epoch > op_epoch {
                    ensure!(!self.retried, "auth loop");
                    self.retried = true;
                    retried_epoch = Some(self.auth_epoch);
                    op_epoch = self.auth_epoch;
                    denied = false;
                    op_closed = false;
                    if matches!(op, Operation::Publish(..)) {
                        ensure!(self.write_guard.as_ref().is_none_or(|f| f()), "stale");
                    }
                    self.send(cmd).await?;
                }
            }
        }
    }
    pub async fn publish<V: EventVerifier, D: IngressDispatcher>(
        &mut self,
        event: Value,
        signer: &impl NostrSigner,
        input: &Ingress<'_, V, D>,
    ) -> Result<Reply> {
        let id = event["id"].as_str().ok_or_else(|| anyhow!("event id"))?;
        ensure!(event["kind"] == 1059, "kind");
        let reply = self
            .exchange(
                Operation::Publish(id, &self.publish_limits.command(&event)?),
                signer,
                input,
            )
            .await?;
        if self.state == State::Degraded && !self.live.is_empty() {
            self.close_live().await?;
        }
        Ok(reply)
    }
    pub async fn listen<V: EventVerifier, D: IngressDispatcher>(
        &mut self,
        signer: &impl NostrSigner,
        input: &Ingress<'_, V, D>,
    ) -> Result<Reply> {
        let reply = self.exchange(Operation::Listen, signer, input).await?;
        if reply == Reply::LiveReauth {
            self.close_live().await?;
            self.transition(State::Degraded);
        }
        Ok(reply)
    }
    pub async fn catch_up<V: EventVerifier, D: IngressDispatcher>(
        &mut self,
        scan: &mut Scan,
        store: &Store,
        limits: Limits,
        signer: &impl NostrSigner,
        input: &Ingress<'_, V, D>,
    ) -> Result<()> {
        self.socket()?;
        ensure!(
            scan.belongs_to(&self.relay, &self.policy),
            "partition mismatch"
        );
        ensure!(limits.slots > 0, "quota");
        ensure!(self.live.is_empty(), "fresh session required");
        let mut restarts = 0usize;
        'scan: loop {
            self.transition(State::CatchingUp);
            input.journal.recover(input.dispatcher).await?;
            let mut constrained = limits.slots <= scan.live.len();
            if constrained {
                scan.rotate(store).await?;
            }
            let turn = Instant::now();
            let live_cap = limits.slots.saturating_sub(1);
            let mut idx = 0;
            while idx < scan.live.len() && self.live.len() < live_cap {
                let p = scan.live[idx].clone();
                let id = self.id();
                let cmd = p.req(&id, None, limits.bytes)?;
                match self
                    .exchange(Operation::Live(&id, &cmd, &p), signer, input)
                    .await?
                {
                    Reply::Received => {
                        self.live.insert(
                            id,
                            LiveSub {
                                page: p,
                                auth_epoch: self.auth_epoch,
                            },
                        );
                        scan.live_accepted(store, idx).await?;
                        if !constrained && limits.slots <= scan.live.len() {
                            constrained = true;
                            scan.rotate(store).await?;
                        }
                        idx += 1;
                    }
                    Reply::Refused => {
                        if scan.live_refused(store, idx).await?
                            && !constrained
                            && limits.slots <= scan.live.len()
                        {
                            constrained = true;
                            scan.rotate(store).await?;
                        }
                        // Pause before the next try only; nothing waits after the last page.
                        if idx < scan.live.len() {
                            tokio::time::sleep(Duration::from_secs(1)).await;
                        }
                    }
                    Reply::LiveReauth => {
                        restarts += 1;
                        if restarts > 3 {
                            self.transition(State::Backoff);
                            bail!("reauth loop");
                        }
                        self.close_live().await?;
                        if let Err(e) = scan.restart(store, (input.clock)(), limits.bytes).await {
                            self.transition(State::Backoff);
                            return Err(e);
                        }
                        continue 'scan;
                    }
                    _ => {
                        self.transition(State::Backoff);
                        bail!("live refused");
                    }
                }
            }
            if scan.live.is_empty() || (live_cap > 0 && self.live.is_empty()) {
                self.transition(State::Backoff);
                bail!("live unavailable");
            }
            while let Some(p) = scan.pending.front().cloned() {
                if constrained && turn.elapsed() >= Duration::from_secs(60) {
                    break;
                }
                let id = self.id();
                let cmd = p.req(&id, Some(limits.page), limits.bytes)?;
                match self
                    .exchange(Operation::History(&id, &cmd, &p), signer, input)
                    .await?
                {
                    Reply::End(n) => {
                        scan.page_done(
                            store,
                            n,
                            limits.page,
                            limits.suspect_cap.is_some_and(|cap| n >= cap),
                        )
                        .await?
                    }
                    Reply::Refused => {
                        scan.refused(store).await?;
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    Reply::LiveReauth => {
                        restarts += 1;
                        if restarts > 3 {
                            self.transition(State::Backoff);
                            bail!("reauth loop");
                        }
                        self.close_live().await?;
                        if let Err(e) = scan.restart(store, (input.clock)(), limits.bytes).await {
                            self.transition(State::Backoff);
                            return Err(e);
                        }
                        continue 'scan;
                    }
                    _ => bail!("history"),
                }
                // Give each constrained connection one page before rotating.
                if constrained {
                    break;
                }
            }
            self.transition(State::Degraded);
            if constrained || scan.resumed {
                bail!("rotating coverage")
            }
            ensure!(
                !self.live.is_empty() && self.live.len() == scan.live.len(),
                "live coverage"
            );
            input.journal.recover(input.dispatcher).await?;
            match self.exchange(Operation::Barrier, signer, input).await? {
                Reply::Received => {}
                Reply::LiveReauth => {
                    restarts += 1;
                    if restarts > 3 {
                        self.transition(State::Backoff);
                        bail!("reauth loop");
                    }
                    self.close_live().await?;
                    if let Err(e) = scan.restart(store, (input.clock)(), limits.bytes).await {
                        self.transition(State::Backoff);
                        return Err(e);
                    }
                    continue 'scan;
                }
                _ => bail!("barrier"),
            }
            scan.commit(store).await?;
            self.transition(State::Live);
            return Ok(());
        }
    }
}
pub struct Limits {
    pub slots: usize,
    pub bytes: usize,
    pub page: usize,
    pub suspect_cap: Option<usize>,
}
enum Operation<'a> {
    Live(&'a str, &'a str, &'a Page),
    Barrier,
    Publish(&'a str, &'a str),
    History(&'a str, &'a str, &'a Page),
    Listen,
}

/// Publish refusals that will not change on retry. `banned:` was seen live:
/// rate limits escalate to a ban.
pub const PERMANENT: [&str; 7] = [
    "blocked:",
    "pow:",
    "msg-too-large",
    "invalid:",
    "restricted:",
    "payment-required:",
    "banned:",
];
#[derive(Default, Clone, Copy)]
pub struct PublishLimits {
    pub command: Option<usize>,
    pub content: Option<usize>,
}
impl PublishLimits {
    pub fn qualifies(&self) -> bool {
        self.command.is_some_and(|n| n >= 32768) && self.content.is_some_and(|n| n >= 28672)
    }
    pub fn command(&self, event: &Value) -> Result<String> {
        let content = event["content"]
            .as_str()
            .ok_or_else(|| anyhow!("content"))?;
        ensure!(
            content.is_ascii() && content.len() <= self.content.unwrap_or(FRAME).min(FRAME),
            "content cap"
        );
        let cmd = json!(["EVENT", event]).to_string();
        ensure!(
            cmd.len() <= self.command.unwrap_or(FRAME).min(FRAME),
            "command cap"
        );
        Ok(cmd)
    }
}
