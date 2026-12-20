use super::{connector::*, url_policy::ApprovedRelay};
use anyhow::{Result, bail, ensure};
use std::collections::HashMap;
use tokio::task::JoinHandle;

/// Clone into callbacks that may outlive a connection. Reset invalidates
/// this token before joining any old task.
#[derive(Clone)]
pub struct Generation {
    number: u64,
    pub(super) mode: ConnectorMode,
    pub(super) network: String,
    cancelled: tokio::sync::watch::Receiver<bool>,
}
impl Generation {
    pub(super) fn same(&self, other: &Self) -> bool {
        self.cancelled.same_channel(&other.cancelled)
    }
    pub fn number(&self) -> u64 {
        self.number
    }
    // A reset takes the write side of the same watch lock. Hold the read
    // side only across rename, never across serialization or fsync.
    pub(super) fn authorize(&self) -> Result<tokio::sync::watch::Ref<'_, bool>> {
        let guard = self.cancelled.borrow();
        ensure!(!*guard && self.cancelled.has_changed().is_ok(), "cancelled");
        Ok(guard)
    }
    pub fn current(&self) -> bool {
        !*self.cancelled.borrow() && self.cancelled.has_changed().is_ok()
    }
    pub async fn cancelled(&mut self) {
        let _ = self.cancelled.wait_for(|v| *v).await;
    }
}
pub struct RelayPool {
    cancel: tokio::sync::watch::Sender<bool>,
    mode: ConnectorMode,
    generation: u64,
    network: String,
    tasks: HashMap<(String, [u8; 32]), JoinHandle<Result<()>>>,
}
impl RelayPool {
    pub fn new(mode: ConnectorMode, generation: u64, network: String) -> Self {
        Self {
            cancel: tokio::sync::watch::channel(false).0,
            mode,
            generation,
            network,
            tasks: HashMap::new(),
        }
    }
    /// The task owns the socket and all operations including DNS and reconnects.
    pub fn start<F, Fut>(&mut self, r: ApprovedRelay, scope: [u8; 32], run: F) -> Result<()>
    where
        F: FnOnce(Connection, Generation) -> Fut + Send + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        if self.mode == ConnectorMode::TorRequired {
            bail!("WaitingForTor")
        }
        ensure!(self.network == r.network, "network");
        self.tasks.retain(|_, t| !t.is_finished());
        let key = (r.url.clone(), scope);
        ensure!(
            self.tasks.len() < 4 && !self.tasks.contains_key(&key),
            "capacity"
        );
        let generation = self.token();
        self.tasks.insert(
            key,
            tokio::spawn(async move {
                run(
                    DirectConnector
                        .connect(&r, scope, generation.clone())
                        .await?,
                    generation,
                )
                .await
            }),
        );
        Ok(())
    }
    pub fn token(&self) -> Generation {
        Generation {
            number: self.generation,
            mode: self.mode,
            network: self.network.clone(),
            cancelled: self.cancel.subscribe(),
        }
    }
    pub async fn reset(&mut self, mode: ConnectorMode, generation: u64, network: String) {
        self.cancel.send_replace(true);
        for t in self.tasks.values() {
            t.abort()
        }
        for (_, t) in self.tasks.drain() {
            let _ = t.await;
        }
        *self = Self::new(mode, generation, network);
    }
}
impl Drop for RelayPool {
    fn drop(&mut self) {
        self.cancel.send_replace(true);
        for t in self.tasks.values() {
            t.abort()
        }
    }
}
