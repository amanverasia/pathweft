use super::url_policy::ApprovedRelay;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

/// Handshake refusals a mock relay still owes: a count, the status to answer
/// with and an optional raw Retry-After header value.
pub struct Handshake {
    pub remaining: usize,
    pub status: u16,
    pub retry_after: Option<String>,
}
impl Default for Handshake {
    fn default() -> Self {
        Self {
            remaining: 0,
            status: 429,
            retry_after: None,
        }
    }
}

pub struct LabRelay {
    pub port: u16,
    pub events: Arc<Mutex<Vec<Value>>>,
    pub connections: Arc<AtomicUsize>,
    pub active: Arc<AtomicUsize>,
    pub refusals: Arc<AtomicUsize>,
    pub attempts: Arc<AtomicUsize>,
    /// Login behaviour: 0 none, 1 challenge on connect and answer AUTH with OK
    /// after accepting the EVENT, 2 the same but refuse the AUTH, 3 answer each
    /// REQ with EOSE before the AUTH OK, 4 hide stored events until the AUTH OK,
    /// 5 like 3 but refuse the AUTH.
    pub login: Arc<AtomicUsize>,
    /// AUTH frames received.
    pub auths: Arc<AtomicUsize>,
    /// REQ frames received.
    pub requests: Arc<AtomicUsize>,
    /// Handshake refusals still owed, with their status and Retry-After.
    pub handshake: Arc<Mutex<Handshake>>,
    /// Close a socket after this many accepted events (0 never).
    pub close_after: Arc<AtomicUsize>,
    /// Close a socket without an answer after this many events (0 never).
    pub drop_after: Arc<AtomicUsize>,
    /// Swallow the answer to the next this many events, leaving the socket open.
    pub silent: Arc<AtomicUsize>,
    /// Store an event id once, as a real relay does (off by default so a
    /// fixture can count repeated frames).
    pub dedupe: Arc<AtomicBool>,
    /// Wait this long before answering an event, so that a pass can be seen at work.
    pub slow_ms: Arc<AtomicUsize>,
    /// Sockets that carried at least one EVENT.
    pub publish_connections: Arc<AtomicUsize>,
    /// Such sockets still open.
    pub publish_active: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for LabRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl LabRelay {
    pub fn url(&self) -> String {
        ApprovedRelay::lab(self.port).url
    }
    pub async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let attempts = Arc::new(AtomicUsize::new(0));
        let refusals = Arc::new(AtomicUsize::new(0));
        let login = Arc::new(AtomicUsize::new(0));
        let auths = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let handshake = Arc::new(Mutex::new(Handshake::default()));
        let close_after = Arc::new(AtomicUsize::new(0));
        let drop_after = Arc::new(AtomicUsize::new(0));
        let silent = Arc::new(AtomicUsize::new(0));
        let dedupe = Arc::new(AtomicBool::new(false));
        let slow_ms = Arc::new(AtomicUsize::new(0));
        let publish_connections = Arc::new(AtomicUsize::new(0));
        let publish_active = Arc::new(AtomicUsize::new(0));
        let task = tokio::spawn({
            let active = active.clone();
            let events = events.clone();
            let connections = connections.clone();
            let refusals = refusals.clone();
            let attempts = attempts.clone();
            let login = login.clone();
            let auths = auths.clone();
            let requests = requests.clone();
            let handshake = handshake.clone();
            let close_after = close_after.clone();
            let drop_after = drop_after.clone();
            let silent = silent.clone();
            let dedupe = dedupe.clone();
            let slow_ms = slow_ms.clone();
            let publish_connections = publish_connections.clone();
            let publish_active = publish_active.clone();
            async move {
                let (tx, _) = tokio::sync::broadcast::channel::<Value>(128);
                while let Ok((stream, _)) = listener.accept().await {
                    connections.fetch_add(1, Ordering::Relaxed);
                    let events = events.clone();
                    let tx = tx.clone();
                    let mut rx = tx.subscribe();
                    let refusals = refusals.clone();
                    let attempts = attempts.clone();
                    let active = active.clone();
                    let login = login.clone();
                    let auths = auths.clone();
                    let requests = requests.clone();
                    let handshake = handshake.clone();
                    let close_after = close_after.clone();
                    let drop_after = drop_after.clone();
                    let silent = silent.clone();
                    let dedupe = dedupe.clone();
                    let slow_ms = slow_ms.clone();
                    let publish_connections = publish_connections.clone();
                    let publish_active = publish_active.clone();
                    tokio::spawn(async move {
                        struct Live(Arc<AtomicUsize>);
                        impl Drop for Live {
                            fn drop(&mut self) {
                                self.0.fetch_sub(1, Ordering::Relaxed);
                            }
                        }
                        active.fetch_add(1, Ordering::Relaxed);
                        let _live = Live(active);
                        if refusals.load(Ordering::Relaxed) == 4 {
                            return;
                        }
                        #[allow(clippy::result_large_err)]
                        let Ok(mut socket) = tokio_tungstenite::accept_hdr_async(
                            stream,
                            move |_req: &tokio_tungstenite::tungstenite::handshake::server::Request, res: tokio_tungstenite::tungstenite::handshake::server::Response| {
                                let mut h = handshake.lock().unwrap();
                                if h.remaining == 0 {
                                    return Ok(res);
                                }
                                h.remaining -= 1;
                                let mut response = tokio_tungstenite::tungstenite::http::Response::builder()
                                    .status(h.status);
                                if let Some(value) = &h.retry_after {
                                    response = response.header("Retry-After", value);
                                }
                                Err(response.body(None).unwrap())
                            },
                        )
                        .await
                        else {
                            return;
                        };
                        // A relay may ask for a login as soon as a client connects,
                        // while still accepting events from it.
                        if login.load(Ordering::Relaxed) != 0
                            && socket
                                .send(Message::text(json!(["AUTH", "lab-challenge"]).to_string()))
                                .await
                                .is_err()
                        {
                            return;
                        }
                        let mut live = Value::Null;
                        let mut logged_in = false;
                        let mut events_here = 0usize;
                        let mut counted = false;
                        let mut _publish_live: Option<Live> = None;
                        loop {
                            let mut frames = vec![];
                            let mut close = false;
                            let mut answer_after = 0;
                            tokio::select! {
                                Ok(event)=rx.recv()=>if !live.is_null(){frames.push(json!(["EVENT",live,event]))},
                                frame=socket.next()=>{
                                    let Some(Ok(frame))=frame else{return};
                                    if frame.is_ping(){let _=socket.flush().await;continue}
                                    let Ok(v)=serde_json::from_slice::<Value>(&frame.into_data()) else{return};
                                    match v[0].as_str(){
                                        Some("REQ")=>{
                                            requests.fetch_add(1,Ordering::Relaxed);
                                            let login=login.load(Ordering::Relaxed);
                                            // Mode 4 hides stored events until the login is answered.
                                            let visible=login!=4 || logged_in;
                                            if visible {
                                                if v[2]["until"].is_null(){live=v[1].clone(); if !v[2]["since"].is_null(){for e in events.lock().unwrap().iter(){frames.push(json!(["EVENT",v[1],e]))}}}
                                                else {for e in events.lock().unwrap().iter(){frames.push(json!(["EVENT",v[1],e]))}}
                                            } else if v[2]["until"].is_null() {
                                                live=v[1].clone();
                                            }
                                            // Modes 3 and 5 answer the request before the login.
                                            frames.push(json!(["EOSE",v[1]]));
                                        }
                                        Some("EVENT")=>{
                                            attempts.fetch_add(1,Ordering::Relaxed);
                                            events_here += 1;
                                            if refusals.load(Ordering::Relaxed)==10{
                                                use tokio_tungstenite::tungstenite::{protocol::{CloseFrame, frame::coding::CloseCode}};
                                                let _=socket.close(Some(CloseFrame{code:CloseCode::Policy,reason:"".into()})).await;
                                                return;
                                            }
                                            let dropped = {
                                                let limit = drop_after.load(Ordering::Relaxed);
                                                limit != 0 && events_here >= limit
                                            };
                                            if dropped {
                                                return;
                                            }
                                            let silent = {
                                                let left = silent.load(Ordering::Relaxed);
                                                left > 0 && silent.fetch_sub(1, Ordering::Relaxed) > 0
                                            };
                                            if !counted {
                                                counted = true;
                                                publish_connections.fetch_add(1,Ordering::Relaxed);
                                                publish_active.fetch_add(1,Ordering::Relaxed);
                                                _publish_live = Some(Live(publish_active.clone()));
                                            }
                                            if !silent {
                                                let refusal=refusals.load(Ordering::Relaxed);
                                                if login.load(Ordering::Relaxed)!=0 || refusal==0{
                                                    let fresh = if dedupe.load(Ordering::Relaxed) {
                                                        // A relay stores an event once, by id; a retry is a duplicate.
                                                        let mut stored = events.lock().unwrap();
                                                        if stored.iter().any(|e| e["id"] == v[1]["id"]) {
                                                            false
                                                        } else {
                                                            stored.push(v[1].clone());
                                                            true
                                                        }
                                                    } else {
                                                        events.lock().unwrap().push(v[1].clone());
                                                        true
                                                    };
                                                    if fresh { let _=tx.send(v[1].clone()); }
                                                }
                                                if login.load(Ordering::Relaxed)!=0 {
                                                    // Accept the event now; the AUTH answer is sent only when the AUTH frame arrives.
                                                    frames.push(json!(["OK",v[1]["id"],true,""]));
                                                } else {
                                                    frames.push(json!(["OK",v[1]["id"],refusal==0 || refusal==3,match refusal{1=>"error:",2=>"blocked:",5=>"rate-limited:",6=>"rate-limited: retry-after=90",7=>"rate-limited: retry-after=18446744073709551615",_=>""}]));
                                                }
                                            }
                                            answer_after = slow_ms.load(Ordering::Relaxed);
                                            let limit = close_after.load(Ordering::Relaxed);
                                            close = limit != 0 && events_here >= limit;
                                        }
                                        Some("AUTH")=>{
                                            let login=login.load(Ordering::Relaxed);
                                            if login!=0 {
                                                auths.fetch_add(1,Ordering::Relaxed);
                                                let ok=matches!(login,1|3|4);
                                                logged_in|=ok;
                                                frames.push(json!(["OK",v[1]["id"],ok,if ok {""} else {"error: auth refused"}]));
                                            }
                                        }
                                        _=>{}
                                    }
                                }
                            }
                            if answer_after > 0 {
                                tokio::time::sleep(std::time::Duration::from_millis(
                                    answer_after as u64,
                                ))
                                .await;
                            }
                            for frame in frames {
                                if socket.send(Message::text(frame.to_string())).await.is_err() {
                                    return;
                                }
                            }
                            if close {
                                return;
                            }
                        }
                    });
                }
            }
        });
        Self {
            port,
            events,
            active,
            connections,
            task,
            refusals,
            attempts,
            login,
            auths,
            requests,
            handshake,
            close_after,
            drop_after,
            silent,
            dedupe,
            slow_ms,
            publish_connections,
            publish_active,
        }
    }
}
