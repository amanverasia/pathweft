//! Relay approval check (E-82 Phase 3). A relay `OK` is not storage: the
//! audit saw relays acknowledge writes they never served, and an in-memory
//! relay silently drop wraps backdated within the NIP-59 window. Before a
//! relay becomes eligible, publish one synthetic maximum-size wrap whose
//! outer timestamp is near the full backdating window, then read it back by
//! recipient tag on a fresh connection.
//!
//! Throwaway keys only: never the device identity, a contact or chat content.
//! Results carry relay reason prefixes, never URLs, keys or event ids.
use super::{
    connector::{DirectConnector, RelayConnector, Socket},
    relay_pool::Generation,
    relay_session::{PERMANENT, PublishLimits},
    url_policy::ApprovedRelay,
};
use anyhow::{Result, anyhow};
use futures_util::{SinkExt, StreamExt};
use pathweft_core::internet::{carrier, keys, nip59, records::Body};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::Message;
use zeroize::Zeroizing;

/// Outer timestamp age the check aims for: most of the 48 h NIP-59 window.
pub const PROBE_AGE: u64 = 40 * 3600;
const WAIT: Duration = Duration::from_secs(10);
#[cfg(not(test))]
const SETTLE: Duration = Duration::from_secs(2);
#[cfg(test)]
const SETTLE: Duration = Duration::from_millis(0);
#[cfg(not(test))]
const RETRY: Duration = Duration::from_secs(10);
#[cfg(test)]
const RETRY: Duration = Duration::from_millis(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Qualification {
    /// Stored and readable by recipient tag without authentication.
    Open,
    /// Readable only when authenticated as the recipient key. Pairwise mode
    /// then costs one connection per contact: custom relays only.
    AuthOneKey,
    /// The write was refused; the relay's machine-readable prefix.
    Refused(String),
    /// Acknowledged but not served back: not stored, dropped as backdated,
    /// or filtered away.
    NotStored,
    /// Reads refused and no usable authentication.
    Unreadable(String),
}
impl Qualification {
    pub fn eligible(&self) -> bool {
        matches!(self, Self::Open | Self::AuthOneKey)
    }
}

fn throwaway() -> Zeroizing<[u8; 32]> {
    loop {
        let s = pathweft_core::random_secret();
        if keys::public_key(&s).is_ok() {
            return s;
        }
    }
}
/// Short ASCII prefix of a relay reason, safe to show and store.
fn prefix(reason: &str) -> String {
    let reason = reason.trim_start();
    reason
        .strip_prefix("ERROR:")
        .unwrap_or(reason)
        .split(':')
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(32)
        .collect()
}

/// One synthetic maximum-size wrap with an outer timestamp at least
/// `PROBE_AGE` old (the oldest of up to 128 wraps if none reaches it).
/// CPU-bound: run off the async workers.
fn probe_event(recipient: &[u8; 32], now: u64) -> Result<(String, Value, u64)> {
    let mut noise = vec![0; carrier::MAX_SIZE];
    for c in noise.chunks_mut(32) {
        c.copy_from_slice(&pathweft_core::random_secret()[..c.len()]);
    }
    let body = Body::Data(noise);
    let mut best: Option<(String, Value, u64)> = None;
    for _ in 0..128 {
        let g = nip59::wrap(&throwaway(), recipient, &body, now)?;
        let event: Value = serde_json::from_str(g.event_json()?)?;
        let t = event["created_at"]
            .as_u64()
            .ok_or_else(|| anyhow!("time"))?;
        if best.as_ref().is_none_or(|b| t < b.2) {
            best = Some((hex::encode(g.id), event, t));
        }
        if now.saturating_sub(t) >= PROBE_AGE {
            break;
        }
    }
    best.ok_or_else(|| anyhow!("wrap"))
}

struct Conn {
    ws: Socket,
    url: String,
    challenge: Option<String>,
}
enum Read {
    Found,
    Missing,
    Closed(String),
}
/// What the readback must match: the probe itself, through the filter.
struct Expect<'a> {
    id: &'a str,
    tag: &'a str,
    created: u64,
}
impl Conn {
    async fn open(r: &ApprovedRelay, policy: Generation) -> Result<Self> {
        let (ws, url, _, _) = DirectConnector
            .connect(r, [0; 32], policy)
            .await?
            .into_parts();
        Ok(Self {
            ws,
            url,
            challenge: None,
        })
    }
    async fn send(&mut self, v: String) -> Result<()> {
        self.ws.send(Message::text(v)).await?;
        Ok(())
    }
    /// Next relay array before `until`; records AUTH challenges.
    async fn next(&mut self, until: Instant) -> Option<Value> {
        loop {
            let m = timeout(
                until.checked_duration_since(Instant::now())?,
                self.ws.next(),
            )
            .await
            .ok()??
            .ok()?;
            let Message::Text(t) = m else { continue };
            let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else {
                continue;
            };
            if v[0] == "AUTH" {
                self.challenge = v[1].as_str().map(str::to_owned);
                continue;
            }
            return Some(v);
        }
    }
    /// The relay's `OK` for `id`; silence or a closed socket is an error.
    async fn ok(&mut self, id: &str) -> Result<(bool, String)> {
        let until = Instant::now() + WAIT;
        while let Some(v) = self.next(until).await {
            if v[0] == "OK" && v[1] == id {
                return Ok((
                    v[2].as_bool().unwrap_or(false),
                    v[3].as_str().unwrap_or("").to_owned(),
                ));
            }
        }
        Err(anyhow!("no reply"))
    }
    /// `Ok(false)` when no challenge is offered or AUTH is refused.
    async fn auth(&mut self, key: &[u8; 32], now: u64) -> Result<bool> {
        let until = Instant::now() + Duration::from_secs(2);
        while self.challenge.is_none() && self.next(until).await.is_some() {}
        let Some(challenge) = self.challenge.take() else {
            return Ok(false);
        };
        let event = nip59::sign_auth(key, &self.url, &challenge, now)?;
        let id = serde_json::from_str::<Value>(&event)?["id"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        self.send(format!("[\"AUTH\",{event}]")).await?;
        Ok(self.ok(&id).await?.0)
    }
    /// `Missing` only after EOSE; a timeout or closed socket is an error.
    async fn req(&mut self, want: &Expect<'_>, filter: &Value) -> Result<Read> {
        self.send(json!(["REQ", "pw-qualify", filter]).to_string())
            .await?;
        let until = Instant::now() + WAIT;
        let mut found = false;
        let mut eose = false;
        while let Some(v) = self.next(until).await {
            if v[1] != "pw-qualify" {
                continue;
            }
            match v[0].as_str() {
                Some("EVENT") => {
                    let e = &v[2];
                    found |= e["id"] == want.id
                        && e["created_at"] == want.created
                        && e["tags"]
                            .as_array()
                            .is_some_and(|t| t.iter().any(|t| t[0] == "p" && t[1] == want.tag));
                }
                Some("EOSE") => {
                    eose = true;
                    break;
                }
                Some("CLOSED") => {
                    return Ok(Read::Closed(v[2].as_str().unwrap_or("").to_owned()));
                }
                _ => {}
            }
        }
        anyhow::ensure!(eose, "no end of stored events");
        let _ = self.send(json!(["CLOSE", "pw-qualify"]).to_string()).await;
        Ok(if found { Read::Found } else { Read::Missing })
    }
}

/// Run the approval check. `Err` means try again later: the relay could
/// not be reached, did not answer, or refused only temporarily (for example
/// `rate-limited:`). `Ok` is a verdict.
pub async fn qualify(
    relay: &ApprovedRelay,
    policy: Generation,
    limits: PublishLimits,
    now: u64,
) -> Result<Qualification> {
    let recipient = throwaway();
    let tag = keys::public_key(&recipient)?;
    let (id, event, created) =
        tokio::task::spawn_blocking(move || probe_event(&tag, now)).await??;
    let Ok(command) = limits.command(&event) else {
        return Ok(Qualification::Refused("msg-too-large".into()));
    };
    let mut writer = Conn::open(relay, policy.clone()).await?;
    writer.send(command.clone()).await?;
    let mut reply = writer.ok(&id).await?;
    if !reply.0 && reply.1.starts_with("auth-required") {
        // Writes need an authenticated connection; use another throwaway key.
        if !writer.auth(&throwaway(), now).await? {
            return Ok(Qualification::Refused("auth-required".into()));
        }
        writer.send(command).await?;
        reply = writer.ok(&id).await?;
    }
    if !reply.0 {
        // Only refusals the publisher also treats as permanent are a verdict.
        anyhow::ensure!(
            PERMANENT.iter().any(|p| reply.1.starts_with(p)),
            "temporary refusal"
        );
        return Ok(Qualification::Refused(prefix(&reply.1)));
    }
    drop(writer);
    tokio::time::sleep(SETTLE).await;
    let tag = hex::encode(tag);
    let want = Expect {
        id: &id,
        tag: &tag,
        created,
    };
    let filter = json!({ "kinds": [1059], "#p": [tag], "since": created.saturating_sub(1) });
    let mut reader = Conn::open(relay, policy).await?;
    let mut read = reader.req(&want, &filter).await?;
    if matches!(read, Read::Missing) {
        // Background writers and clustered relays may serve it a little later.
        tokio::time::sleep(RETRY).await;
        read = reader.req(&want, &filter).await?;
    }
    let closed = match read {
        Read::Found => return Ok(Qualification::Open),
        Read::Missing => None,
        Read::Closed(reason) => Some(reason),
    };
    if reader.auth(&recipient, now).await? {
        return Ok(match reader.req(&want, &filter).await? {
            Read::Found => Qualification::AuthOneKey,
            Read::Missing => Qualification::NotStored,
            Read::Closed(reason) => Qualification::Unreadable(prefix(&reason)),
        });
    }
    Ok(match closed {
        Some(reason) => Qualification::Unreadable(prefix(&reason)),
        None => Qualification::NotStored,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internet::{connector::ConnectorMode, relay_pool::RelayPool};
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    #[derive(Clone, Copy)]
    enum Mode {
        Store,
        AckDrop,
        DropOlder(u64),
        AuthRead,
        AuthWrite,
        Refuse,
        RateLimited,
        Unreadable,
        NoEose,
    }
    fn clock() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }
    /// Minimal relay with one storage or access policy.
    async fn relay(mode: Mode) -> (u16, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let stored = Arc::new(Mutex::new(Vec::<Value>::new()));
        let events = stored.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let events = events.clone();
                tokio::spawn(async move {
                    let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    let send = |v: Value| Message::text(v.to_string());
                    if matches!(mode, Mode::AuthRead | Mode::AuthWrite) {
                        let _ = ws.send(send(json!(["AUTH", "challenge"]))).await;
                    }
                    let mut authed: Option<String> = None;
                    while let Some(Ok(m)) = ws.next().await {
                        let Ok(v) = serde_json::from_slice::<Value>(&m.into_data()) else {
                            continue;
                        };
                        let out = match v[0].as_str() {
                            Some("AUTH") => {
                                authed = v[1]["pubkey"].as_str().map(str::to_owned);
                                vec![json!(["OK", v[1]["id"], true, ""])]
                            }
                            Some("EVENT") => {
                                let e = v[1].clone();
                                let (ok, reason) = match mode {
                                    Mode::Refuse => (false, "blocked: probe"),
                                    Mode::RateLimited => (false, "rate-limited: slow down"),
                                    Mode::AuthWrite if authed.is_none() => {
                                        (false, "auth-required: you must auth")
                                    }
                                    _ => (true, ""),
                                };
                                let age = clock().saturating_sub(e["created_at"].as_u64().unwrap());
                                let keep = ok
                                    && match mode {
                                        Mode::AckDrop => false,
                                        Mode::DropOlder(n) => age < n,
                                        _ => true,
                                    };
                                if keep {
                                    events.lock().unwrap().push(e.clone());
                                }
                                vec![json!(["OK", e["id"], ok, reason])]
                            }
                            Some("REQ") if matches!(mode, Mode::NoEose) => vec![],
                            Some("REQ") if matches!(mode, Mode::Unreadable) => {
                                vec![json!(["CLOSED", v[1], "ERROR: restricted: no reads"])]
                            }
                            Some("REQ") => {
                                if matches!(mode, Mode::AuthRead) && authed.is_none() {
                                    vec![json!(["CLOSED", v[1], "auth-required: you must auth"])]
                                } else {
                                    let want = v[2]["#p"][0].as_str().unwrap_or("").to_owned();
                                    let mut out: Vec<Value> = events
                                        .lock()
                                        .unwrap()
                                        .iter()
                                        .filter(|e| e["tags"][0][1] == want.as_str())
                                        .filter(|_| {
                                            !matches!(mode, Mode::AuthRead)
                                                || authed.as_deref() == Some(want.as_str())
                                        })
                                        .map(|e| json!(["EVENT", v[1], e]))
                                        .collect();
                                    out.push(json!(["EOSE", v[1]]));
                                    out
                                }
                            }
                            _ => vec![],
                        };
                        for v in out {
                            if ws.send(send(v)).await.is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        });
        (port, stored, task)
    }

    async fn attempt(mode: Mode) -> (Result<Qualification>, Vec<Value>) {
        let (port, stored, task) = relay(mode).await;
        let pool = RelayPool::new(ConnectorMode::Direct, 1, "lab".into());
        let q = qualify(
            &ApprovedRelay::lab(port),
            pool.token(),
            PublishLimits::default(),
            clock(),
        )
        .await;
        task.abort();
        let events = stored.lock().unwrap().clone();
        (q, events)
    }
    async fn check(mode: Mode) -> (Qualification, Vec<Value>) {
        let (q, events) = attempt(mode).await;
        (q.unwrap(), events)
    }

    #[tokio::test]
    async fn an_open_relay_that_stores_backdated_wraps_qualifies() {
        let (q, events) = check(Mode::Store).await;
        assert_eq!(q, Qualification::Open);
        assert!(q.eligible());
        // The probe is a maximum-size wrap near the full backdating window.
        let e = &events[0];
        assert!(clock() - e["created_at"].as_u64().unwrap() >= PROBE_AGE);
        assert!(json!(["EVENT", e]).to_string().len() > 27_000);
    }

    #[tokio::test]
    async fn acknowledged_but_unserved_or_age_capped_relays_do_not() {
        assert_eq!(check(Mode::AckDrop).await.0, Qualification::NotStored);
        let (q, _) = check(Mode::DropOlder(24 * 3600)).await;
        assert_eq!(q, Qualification::NotStored);
        assert!(!q.eligible());
    }

    #[tokio::test]
    async fn authentication_and_refusals_are_classified() {
        assert_eq!(check(Mode::AuthRead).await.0, Qualification::AuthOneKey);
        assert_eq!(check(Mode::AuthWrite).await.0, Qualification::Open);
        assert_eq!(
            check(Mode::Refuse).await.0,
            Qualification::Refused("blocked".into())
        );
        let tiny = PublishLimits {
            command: Some(4096),
            content: None,
        };
        let (port, _, task) = relay(Mode::Store).await;
        let pool = RelayPool::new(ConnectorMode::Direct, 1, "lab".into());
        let q = qualify(&ApprovedRelay::lab(port), pool.token(), tiny, clock())
            .await
            .unwrap();
        task.abort();
        assert_eq!(q, Qualification::Refused("msg-too-large".into()));
        assert_eq!(
            check(Mode::Unreadable).await.0,
            Qualification::Unreadable("restricted".into())
        );
    }

    #[tokio::test]
    async fn silence_and_temporary_refusals_mean_try_again_not_a_verdict() {
        // A relay that never finishes the readback must not be judged NotStored.
        assert!(attempt(Mode::NoEose).await.0.is_err());
        assert!(attempt(Mode::RateLimited).await.0.is_err());
    }

    /// Live check against owner-approved relays (one synthetic event each).
    #[tokio::test]
    #[ignore = "live public relays: owner-approved synthetic probes only"]
    async fn live_qualify() {
        let pool = RelayPool::new(ConnectorMode::Direct, 1, "audit".into());
        for url in std::env::var("PW_AUDIT_RELAYS").unwrap().split(',') {
            let r = ApprovedRelay::new(url, &[url.to_string()], "audit".into(), None).unwrap();
            let q = qualify(&r, pool.token(), PublishLimits::default(), clock()).await;
            println!("{url} {:?}", q.map_err(|e| e.to_string()));
        }
    }
}
