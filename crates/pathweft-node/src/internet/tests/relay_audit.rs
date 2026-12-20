//! E-82 Phase 3 live public relay compatibility probe. Ignored by default;
//! it only runs when an owner names approved relays. Every event is a
//! synthetic kind 1059 gift wrap with random content, signed by throwaway
//! keys. No production identity, contact or chat content is ever used.
//!
//! Probe:    PW_AUDIT_RELAYS=wss://a.example/,wss://b.example/ \
//!           PW_AUDIT_STATE=<file> PW_AUDIT_OUT=<dir> \
//!           cargo test -p pathweft-node --lib live_relay_audit -- --ignored --nocapture
//! Readback: same with PW_AUDIT_MODE=readback (retention over time).
//!
//! Reports hold relay hosts, limits, counts and relay reason prefixes only.
//! The state file holds the throwaway recipient secrets needed for later
//! authenticated readback; keep it outside the repository.
use super::super::{
    connector::{DirectConnector, RelayConnector, Socket},
    relay_pool::RelayPool,
    url_policy::ApprovedRelay,
};
use anyhow::{Result, anyhow};
use futures_util::{SinkExt, StreamExt};
use pathweft_core::internet::{carrier, keys, nip59, records::Body};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

const WAIT: Duration = Duration::from_secs(10);
/// W + J + 2S: the spec's initial lookback.
const LOOKBACK: u64 = 7 * 86400 + 172_800 + 1800;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
fn secret() -> [u8; 32] {
    loop {
        let s = *pathweft_core::random_secret();
        if keys::public_key(&s).is_ok() {
            return s;
        }
    }
}
fn public(s: &[u8; 32]) -> String {
    hex::encode(keys::public_key(s).unwrap())
}
fn noise(n: usize) -> Vec<u8> {
    let mut v = vec![0; n];
    for c in v.chunks_mut(32) {
        let s = pathweft_core::random_secret();
        c.copy_from_slice(&s[..c.len()]);
    }
    v
}
/// Machine-readable prefix plus a short excerpt of a relay message.
fn reason(m: &str) -> String {
    m.chars().take(80).collect()
}

struct Gift {
    id: String,
    command: String,
    created_at: u64,
}
fn gift(recipient: &[u8; 32], bytes: usize, at: u64) -> Result<Gift> {
    let g = nip59::wrap(
        &secret(),
        &keys::public_key(recipient)?,
        &Body::Data(noise(bytes)),
        at,
    )?;
    let event = g.event_json()?;
    let v: Value = serde_json::from_str(event)?;
    Ok(Gift {
        id: hex::encode(g.id),
        created_at: v["created_at"].as_u64().unwrap_or(0),
        command: format!("[\"EVENT\",{event}]"),
    })
}

struct Probe {
    ws: Socket,
    url: String,
    challenge: Option<String>,
    notices: Vec<String>,
}
#[derive(Default, Serialize)]
struct Published {
    ok: Option<bool>,
    message: String,
    command_bytes: usize,
    outer_age_s: u64,
    ms: u128,
}
#[derive(Default, Serialize)]
struct Read {
    ids: Vec<String>,
    oldest: Option<u64>,
    eose: bool,
    closed: Option<String>,
    ms: u128,
}
impl Probe {
    async fn open(r: &ApprovedRelay, pool: &RelayPool) -> Result<Self> {
        let c = DirectConnector.connect(r, [0; 32], pool.token()).await?;
        let (ws, url, _, _) = c.into_parts();
        Ok(Self {
            ws,
            url,
            challenge: None,
            notices: vec![],
        })
    }
    /// Later connections retry: some relays refuse rapid reconnects.
    async fn reopen(r: &ApprovedRelay, pool: &RelayPool, step: &str) -> Result<Self> {
        let mut last = anyhow!("unreached");
        for attempt in 0..3 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            match Self::open(r, pool).await {
                Ok(p) => return Ok(p),
                Err(e) => last = e,
            }
        }
        Err(anyhow!("{step}: {last}"))
    }
    async fn send(&mut self, text: String) -> Result<()> {
        self.ws.send(Message::text(text)).await?;
        Ok(())
    }
    /// Next relay array within the deadline. Records AUTH and NOTICE.
    async fn next(&mut self, until: Instant) -> Option<Value> {
        loop {
            let left = until.checked_duration_since(Instant::now())?;
            let m = timeout(left, self.ws.next()).await.ok()??.ok()?;
            let Message::Text(t) = m else { continue };
            let Ok(v) = serde_json::from_str::<Value>(t.as_str()) else {
                continue;
            };
            match v[0].as_str() {
                Some("AUTH") => self.challenge = v[1].as_str().map(str::to_owned),
                Some("NOTICE") => {
                    if self.notices.len() < 8 {
                        self.notices.push(reason(v[1].as_str().unwrap_or("")));
                    }
                }
                _ => return Some(v),
            }
        }
    }
    async fn publish(&mut self, g: &Gift) -> Result<Published> {
        let start = Instant::now();
        self.send(g.command.clone()).await?;
        let mut out = Published {
            command_bytes: g.command.len(),
            outer_age_s: now().saturating_sub(g.created_at),
            ..Default::default()
        };
        let until = Instant::now() + WAIT;
        while let Some(v) = self.next(until).await {
            if v[0] == "OK" && v[1] == g.id.as_str() {
                out.ok = v[2].as_bool();
                out.message = reason(v[3].as_str().unwrap_or(""));
                break;
            }
        }
        out.ms = start.elapsed().as_millis();
        Ok(out)
    }
    async fn req(&mut self, filter: Value) -> Result<Read> {
        let start = Instant::now();
        let sub = hex::encode(noise(6));
        self.send(json!(["REQ", sub, filter]).to_string()).await?;
        let mut out = Read::default();
        let until = Instant::now() + WAIT;
        while let Some(v) = self.next(until).await {
            if v[1] != sub.as_str() {
                continue;
            }
            match v[0].as_str() {
                Some("EVENT") => {
                    if let Some(id) = v[2]["id"].as_str() {
                        out.ids.push(id.to_owned())
                    }
                    if let Some(t) = v[2]["created_at"].as_u64() {
                        out.oldest = Some(out.oldest.map_or(t, |o| o.min(t)));
                    }
                }
                Some("EOSE") => {
                    out.eose = true;
                    break;
                }
                Some("CLOSED") => {
                    out.closed = Some(reason(v[2].as_str().unwrap_or("")));
                    break;
                }
                _ => {}
            }
        }
        let _ = self.send(json!(["CLOSE", sub]).to_string()).await;
        out.ms = start.elapsed().as_millis();
        Ok(out)
    }
    /// Wait briefly for a challenge if none arrived yet.
    async fn await_challenge(&mut self) {
        let until = Instant::now() + Duration::from_secs(2);
        while self.challenge.is_none() && self.next(until).await.is_some() {}
    }
    async fn auth(&mut self, key: &[u8; 32]) -> Result<Option<(bool, String)>> {
        self.await_challenge().await;
        let Some(challenge) = self.challenge.clone() else {
            return Ok(None);
        };
        let event = nip59::sign_auth(key, &self.url, &challenge, now())?;
        let id = serde_json::from_str::<Value>(&event)?["id"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        self.send(format!("[\"AUTH\",{event}]")).await?;
        let until = Instant::now() + WAIT;
        while let Some(v) = self.next(until).await {
            if v[0] == "OK" && v[1] == id.as_str() {
                return Ok(Some((
                    v[2].as_bool().unwrap_or(false),
                    reason(v[3].as_str().unwrap_or("")),
                )));
            }
        }
        Ok(Some((false, "no reply".into())))
    }
}

/// Throwaway inboxes kept for later readback.
#[derive(Default, Serialize, Deserialize)]
struct State {
    relays: BTreeMap<String, Vec<Stored>>,
}
#[derive(Serialize, Deserialize)]
struct Stored {
    label: String,
    id: String,
    recipient: String,
    secret: String,
    published: u64,
    created_at: u64,
}

fn roots() -> Result<rustls::RootCertStore> {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    let pem = std::fs::read("/etc/ssl/certs/ca-certificates.crt")?;
    let mut roots = rustls::RootCertStore::empty();
    for c in CertificateDer::pem_slice_iter(&pem) {
        let _ = roots.add(c?);
    }
    Ok(roots)
}

fn tags(read: &Read, expected: &[(&str, &str)]) -> BTreeMap<String, bool> {
    expected
        .iter()
        .map(|(label, id)| (label.to_string(), read.ids.iter().any(|x| x == id)))
        .collect()
}

async fn audit(url: &str, pool: &RelayPool, state: &mut State) -> Result<Value> {
    let r = ApprovedRelay::new(url, &[url.to_string()], "audit".into(), None)?;
    let mut report = serde_json::Map::new();
    report.insert("relay".into(), json!(url));
    report.insert("date".into(), json!(now()));
    let nip11 = DirectConnector.nip11(&r, roots()?).await;
    report.insert(
        "nip11".into(),
        match &nip11 {
            Ok(v) => json!({
                "software": v["software"], "version": v["version"],
                "supported_nips": v["supported_nips"], "limitation": v["limitation"],
                "retention": v["retention"], "fees": v["fees"],
            }),
            Err(e) => json!({ "error": reason(&e.to_string()) }),
        },
    );
    let start = Instant::now();
    let mut a = match Probe::open(&r, pool).await {
        Ok(p) => p,
        Err(e) => {
            report.insert("connect".into(), json!(reason(&e.to_string())));
            return Ok(Value::Object(report));
        }
    };
    report.insert(
        "connect".into(),
        json!({ "tls": "ok", "ms": start.elapsed().as_millis() }),
    );
    let t = now();
    let (r1, r2, r3) = (secret(), secret(), secret());
    let small = gift(&r1, 200, t)?;
    let max = gift(&r2, carrier::MAX_SIZE, t)?;
    // Rumor 48 h back; the outer layer is backdated up to 48 h further.
    let old = gift(&r3, 200, t - 172_800 - 60)?;
    let mut writes = serde_json::Map::new();
    for (label, g, key) in [
        ("small", &small, &r1),
        ("max", &max, &r2),
        ("backdated", &old, &r3),
    ] {
        let p = a.publish(g).await?;
        if p.ok == Some(true) {
            state.relays.entry(url.into()).or_default().push(Stored {
                label: label.into(),
                id: g.id.clone(),
                recipient: public(key),
                secret: hex::encode(key),
                published: t,
                created_at: g.created_at,
            });
        }
        writes.insert(label.into(), serde_json::to_value(p)?);
    }
    // Relays that refuse the random outer signer: write again over a
    // connection authenticated as an unrelated writer key.
    let needs_auth = writes.values().any(|w| {
        w["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("auth-required"))
    });
    report.insert("writes".into(), Value::Object(writes));
    if needs_auth {
        let mut retry = serde_json::Map::new();
        retry.insert("auth".into(), json!(a.auth(&secret()).await?));
        for (label, g, key) in [
            ("small", &small, &r1),
            ("max", &max, &r2),
            ("backdated", &old, &r3),
        ] {
            let p = a.publish(g).await?;
            if p.ok == Some(true) {
                state.relays.entry(url.into()).or_default().push(Stored {
                    label: label.into(),
                    id: g.id.clone(),
                    recipient: public(key),
                    secret: hex::encode(key),
                    published: t,
                    created_at: g.created_at,
                });
            }
            retry.insert(label.into(), serde_json::to_value(p)?);
        }
        report.insert("writes_after_auth".into(), Value::Object(retry));
    }
    report.insert(
        "challenge_on_write_socket".into(),
        json!(a.challenge.is_some()),
    );

    // Unauthenticated readback on a fresh connection.
    let expected = [
        ("small", small.id.as_str()),
        ("max", max.id.as_str()),
        ("backdated", old.id.as_str()),
    ];
    let mut b = Probe::reopen(&r, pool, "read socket").await?;
    let by_tag = b
        .req(
            json!({ "kinds": [1059], "#p": [public(&r1), public(&r2), public(&r3)],
                     "since": t - LOOKBACK, "limit": 50 }),
        )
        .await?;
    let by_id = b.req(json!({ "ids": [small.id, max.id, old.id] })).await?;
    b.await_challenge().await;
    report.insert(
        "read_unauthenticated".into(),
        json!({
            "by_tag": tags(&by_tag, &expected), "by_tag_closed": by_tag.closed,
            "by_tag_eose": by_tag.eose, "by_id": tags(&by_id, &expected),
            "by_id_closed": by_id.closed, "challenge": b.challenge.is_some(),
        }),
    );

    // NIP-42 matrix, only when the relay offers a challenge.
    let mut auth = serde_json::Map::new();
    if a.challenge.is_some() || b.challenge.is_some() || by_tag.closed.is_some() {
        let u = secret();
        let mut c = Probe::reopen(&r, pool, "auth socket").await?;
        auth.insert("as_r1".into(), json!(c.auth(&r1).await?));
        let one = c
            .req(json!({ "kinds": [1059], "#p": [public(&r1)] }))
            .await?;
        let mixed = c
            .req(json!({ "kinds": [1059], "#p": [public(&r1), public(&r2)] }))
            .await?;
        auth.insert(
            "one_matching_key".into(),
            json!({ "tags": tags(&one, &expected[..1]), "closed": one.closed }),
        );
        auth.insert(
            "mixed_authorized_unauthorized".into(),
            json!({ "tags": tags(&mixed, &expected[..2]), "closed": mixed.closed }),
        );
        auth.insert("then_r2_same_socket".into(), json!(c.auth(&r2).await?));
        let both = c
            .req(json!({ "kinds": [1059], "#p": [public(&r1), public(&r2)] }))
            .await?;
        auth.insert(
            "multiple_keys_one_socket".into(),
            json!({ "tags": tags(&both, &expected[..2]), "closed": both.closed }),
        );
        let mut d = Probe::reopen(&r, pool, "unrelated socket").await?;
        auth.insert("as_unrelated".into(), json!(d.auth(&u).await?));
        let other = d
            .req(json!({ "kinds": [1059], "#p": [public(&r1)] }))
            .await?;
        auth.insert(
            "unrelated_reader".into(),
            json!({ "tags": tags(&other, &expected[..1]), "closed": other.closed }),
        );
        let w = d.publish(&gift(&secret(), 200, now())?).await?;
        auth.insert(
            "unrelated_authenticated_writer".into(),
            serde_json::to_value(w)?,
        );
    }
    report.insert("auth".into(), Value::Object(auth));

    // EOSE pagination over one inbox.
    let r4 = secret();
    let mut published = BTreeSet::new();
    for _ in 0..4 {
        let g = gift(&r4, 200, now())?;
        if a.publish(&g).await?.ok == Some(true) {
            published.insert(g.id);
        }
    }
    // `until` is inclusive: page from the oldest timestamp seen, and step
    // one second back when a full page holds nothing new (equal-second tie).
    let mut seen = BTreeSet::new();
    let mut until: Option<u64> = None;
    let mut pages = 0;
    let mut stalled = false;
    let mut over_limit = false;
    while pages < 8 && seen.len() < published.len() {
        let mut f = json!({ "kinds": [1059], "#p": [public(&r4)], "limit": 2 });
        if let Some(u) = until {
            f["until"] = json!(u);
        }
        let page = b.req(f).await?;
        pages += 1;
        over_limit |= page.ids.len() > 2;
        let Some(oldest) = page.oldest else { break };
        let fresh: Vec<_> = page
            .ids
            .iter()
            .filter(|i| !seen.contains(*i))
            .cloned()
            .collect();
        stalled |= fresh.is_empty();
        until = Some(if fresh.is_empty() {
            oldest.saturating_sub(1)
        } else {
            oldest
        });
        seen.extend(fresh);
    }
    report.insert(
        "pagination".into(),
        json!({ "published": published.len(), "seen": seen.len(), "pages": pages,
                "tie_steps": stalled, "ignored_limit": over_limit }),
    );

    // Filter caps: the wanted key among many random ones.
    let mut caps = serde_json::Map::new();
    for n in [16usize, 64, 256] {
        let mut keys: Vec<String> = (1..n).map(|_| public(&secret())).collect();
        keys.push(public(&r1));
        let read = b.req(json!({ "kinds": [1059], "#p": keys })).await?;
        caps.insert(
            n.to_string(),
            json!({ "found": tags(&read, &expected[..1])["small"], "eose": read.eose,
                    "closed": read.closed }),
        );
    }
    report.insert("filter_caps".into(), Value::Object(caps));

    // Burst: six small writes back to back, then collect replies.
    let r5 = secret();
    let burst: Vec<Gift> = (0..6)
        .map(|_| gift(&r5, 200, now()))
        .collect::<Result<_>>()?;
    for g in &burst {
        a.send(g.command.clone()).await?;
    }
    let mut replies = BTreeMap::new();
    let deadline = Instant::now() + WAIT;
    while replies.len() < burst.len() {
        let Some(v) = a.next(deadline).await else {
            break;
        };
        if v[0] == "OK"
            && let Some(id) = v[1].as_str()
            && burst.iter().any(|g| g.id == id)
        {
            replies.insert(
                id.to_owned(),
                (
                    v[2].as_bool().unwrap_or(false),
                    reason(v[3].as_str().unwrap_or("")),
                ),
            );
        }
    }
    let accepted = replies.values().filter(|(ok, _)| *ok).count();
    let refusals: BTreeSet<String> = replies
        .values()
        .filter(|(ok, _)| !ok)
        .map(|(_, m)| m.split(':').next().unwrap_or("").to_owned())
        .collect();
    report.insert(
        "burst".into(),
        json!({ "sent": burst.len(), "accepted": accepted, "replied": replies.len(),
                "refusal_prefixes": refusals }),
    );
    let mut notices = a.notices.clone();
    notices.extend(b.notices.clone());
    report.insert("notices".into(), json!(notices));
    Ok(Value::Object(report))
}

async fn readback(url: &str, stored: &[Stored], pool: &RelayPool) -> Result<Value> {
    let r = ApprovedRelay::new(url, &[url.to_string()], "audit".into(), None)?;
    let mut p = Probe::reopen(&r, pool, "readback socket").await?;
    let ids: Vec<_> = stored.iter().map(|s| s.id.clone()).collect();
    let by_id = p.req(json!({ "ids": ids })).await?;
    let mut items = vec![];
    for s in stored {
        let mut q = Probe::reopen(&r, pool, "readback tag socket").await?;
        let mut read = q
            .req(json!({ "kinds": [1059], "#p": [s.recipient], "since": s.created_at.saturating_sub(1) }))
            .await?;
        let mut authed = None;
        if read.closed.is_some() || !read.ids.contains(&s.id) {
            let mut key = [0; 32];
            hex::decode_to_slice(&s.secret, &mut key)?;
            authed = q.auth(&key).await?;
            if authed.as_ref().is_some_and(|a| a.0) {
                read = q
                    .req(json!({ "kinds": [1059], "#p": [s.recipient] }))
                    .await?;
            }
        }
        items.push(json!({
            "label": s.label, "age_h": now().saturating_sub(s.published) / 3600,
            "by_id": by_id.ids.contains(&s.id), "by_tag": read.ids.contains(&s.id),
            "closed": read.closed, "auth": authed,
        }));
    }
    Ok(json!({ "relay": url, "date": now(), "items": items, "notices": p.notices }))
}

#[tokio::test]
#[ignore = "live public relays: owner-approved synthetic probes only"]
async fn live_relay_audit() -> Result<()> {
    let relays: Vec<String> = std::env::var("PW_AUDIT_RELAYS")
        .map_err(|_| anyhow!("PW_AUDIT_RELAYS not set"))?
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let state_path = std::env::var("PW_AUDIT_STATE").map_err(|_| anyhow!("PW_AUDIT_STATE"))?;
    let out = std::env::var("PW_AUDIT_OUT").map_err(|_| anyhow!("PW_AUDIT_OUT"))?;
    let mode = std::env::var("PW_AUDIT_MODE").unwrap_or_else(|_| "probe".into());
    let pool = RelayPool::new(
        super::super::connector::ConnectorMode::Direct,
        1,
        "audit".into(),
    );
    let mut state: State = std::fs::read(&state_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let mut results = vec![];
    for url in &relays {
        let result = if mode == "readback" {
            let stored = state.relays.get(url).map(Vec::as_slice).unwrap_or(&[]);
            timeout(Duration::from_secs(180), readback(url, stored, &pool)).await
        } else {
            timeout(Duration::from_secs(300), audit(url, &pool, &mut state)).await
        };
        let value = match result {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => json!({ "relay": url, "error": reason(&e.to_string()) }),
            Err(_) => json!({ "relay": url, "error": "timeout" }),
        };
        println!("{}", serde_json::to_string(&value)?);
        results.push(value);
    }
    std::fs::create_dir_all(&out)?;
    let file = format!("{out}/{mode}-{}.json", now());
    std::fs::write(&file, serde_json::to_vec_pretty(&results)?)?;
    if mode != "readback" {
        if let Some(dir) = std::path::Path::new(&state_path).parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&state_path, serde_json::to_vec(&state)?)?;
    }
    Ok(())
}
