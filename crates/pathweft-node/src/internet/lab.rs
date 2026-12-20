use super::url_policy::ApprovedRelay;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

pub struct LabRelay {
    pub port: u16,
    pub events: Arc<Mutex<Vec<Value>>>,
    pub connections: Arc<AtomicUsize>,
    pub active: Arc<AtomicUsize>,
    pub refusals: Arc<AtomicUsize>,
    pub attempts: Arc<AtomicUsize>,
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
        let task = tokio::spawn({
            let active = active.clone();
            let events = events.clone();
            let connections = connections.clone();
            let refusals = refusals.clone();
            let attempts = attempts.clone();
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
                        let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
                            return;
                        };
                        let mut live = Value::Null;
                        loop {
                            let mut frames = vec![];
                            tokio::select! {
                                Ok(event)=rx.recv()=>if !live.is_null(){frames.push(json!(["EVENT",live,event]))},
                                frame=socket.next()=>{
                                    let Some(Ok(frame))=frame else{return};
                                    if frame.is_ping(){let _=socket.flush().await;continue}
                                    let Ok(v)=serde_json::from_slice::<Value>(&frame.into_data()) else{return};
                                    match v[0].as_str(){
                                        Some("REQ")=>{
                                            if v[2]["until"].is_null(){live=v[1].clone(); if !v[2]["since"].is_null(){for e in events.lock().unwrap().iter(){frames.push(json!(["EVENT",v[1],e]))}}}
                                            else {for e in events.lock().unwrap().iter(){frames.push(json!(["EVENT",v[1],e]))}}
                                            frames.push(json!(["EOSE",v[1]]));
                                        }
                                        Some("EVENT")=>{
                                            attempts.fetch_add(1,Ordering::Relaxed);
                                            let refusal=refusals.load(Ordering::Relaxed);
                                            if refusal==0{
                                                events.lock().unwrap().push(v[1].clone());
                                                let _=tx.send(v[1].clone());
                                            }
                                            frames.push(json!(["OK",v[1]["id"],refusal==0 || refusal==3,match refusal{1=>"error:",2=>"blocked:",_=>""}]));
                                        }
                                        _=>{}
                                    }
                                }
                            }
                            for frame in frames {
                                if socket.send(Message::text(frame.to_string())).await.is_err() {
                                    return;
                                }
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
        }
    }
}
