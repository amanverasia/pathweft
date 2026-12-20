//! Linux (BlueZ) peripheral role: advertise the Pathweft service and accept
//! LE L2CAP links. Never changes adapter power, pairing, discoverability
//! settings or the system Bluetooth service, and never calls the generic
//! `Device.Connect` (it can start a classic connection to dual-mode peers).

use crate::{
    PSM_CHARACTERISTIC_UUID, SERVICE_UUID, advertised_name, bridge,
    cooldown::{COOLDOWN, Cooldowns, RECHECK, other_link},
};
use anyhow::{Context, Result, ensure};
use bluer::{
    adv::Advertisement,
    gatt::local::{Application, Characteristic, CharacteristicRead, Service},
    l2cap::{SocketAddr as L2capAddr, StreamListener},
};
use futures::FutureExt;
use std::{collections::BTreeSet, time::Duration};

const CONNECT_POLL_INTERVAL: Duration = Duration::from_millis(25);
const CONNECT_ERROR_PEEK_TIMEOUT: Duration = Duration::from_millis(50);
/// Pause after an `accept` error that may pass (security review B-2, PENDING S-19).
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(100);
/// Most advertisers remembered as candidates within one scan.
const MAX_CANDIDATES: usize = 8;

/// Scan using LE only and obtain the PSM from advertising data. The link uses
/// LE L2CAP directly, never the generic Device.Connect on dual-mode peers.
pub async fn connect(
    target: bridge::LinkTarget,
    peer: Option<bluer::Address>,
    events: bridge::Events,
) -> Result<()> {
    target.validate()?;
    use bluer::{DiscoveryFilter, DiscoveryTransport, l2cap::Stream};
    use futures::StreamExt;
    use tokio::time::{sleep, timeout};
    let service: uuid::Uuid = SERVICE_UUID.parse()?;
    let session = bluer::Session::new().await?;
    let adapter = session.default_adapter().await?;
    ensure!(
        adapter.is_powered().await?,
        "Bluetooth adapter is off; Pathweft does not turn it on"
    );
    adapter
        .set_discovery_filter(DiscoveryFilter {
            transport: DiscoveryTransport::Le,
            uuids: std::collections::HashSet::from([service]),
            ..Default::default()
        })
        .await?;
    // Advertisers whose links failed or ended quickly, kept across scans (review B-3, S-20).
    let mut cooldowns = Cooldowns::default();
    loop {
        events("scanning", serde_json::json!({}));
        let (running, selected, opened) = {
            let discovered = adapter.discover_devices_with_changes().await?;
            let updates = discovered
                .then(|change| advertised_channel(&adapter, change, peer, service))
                .filter_map(|value| futures::future::ready(value.transpose()));
            // Cached DeviceAdded entries may contain the old channel. Keep
            // scanning across failed dials so a fresh advertisement can update
            // it, rather than repeatedly stopping at the same cached entry.
            establish_link(
                updates,
                |address: L2capAddr| {
                    let events = events.clone();
                    async move {
                        events("discovered", serde_json::json!({"psm":address.psm}));
                        match timeout(Duration::from_secs(20), async {
                            let stream = Stream::connect(address).await?;
                            wait_le_connected(&stream).await?;
                            Ok::<_, anyhow::Error>(stream)
                        })
                        .await
                        {
                            Ok(Ok(stream)) => Ok(stream),
                            result => {
                                events(
                                    "connect_failed",
                                    serde_json::json!({"error":format!("{result:?}")}),
                                );
                                anyhow::bail!("BLE channel dial failed")
                            }
                        }
                    }
                },
                Duration::from_secs(1),
                target.clone(),
                events.clone(),
                &mut cooldowns,
            )
            .await?
        }; // Release discovery once the link survives asynchronous setup errors.
        // A link that ends with an error is a dropped link: scan again (review B-1, S-19).
        if let Err(error) = running.await {
            events(
                "link_failed",
                serde_json::json!({"error": format!("{error:#}")}),
            );
        }
        // A link that ended within 15 s pauses its advertiser (review B-3, S-20).
        if cooldowns.finished(
            &selected,
            opened,
            std_now(),
            other_link(&target, || {}).await,
        ) {
            events(
                "peer_paused",
                serde_json::json!({"seconds": COOLDOWN.as_secs()}),
            );
        }
        sleep(Duration::from_secs(1)).await;
    }
}

/// Wait until Linux BlueZ finishes transitioning the LE L2CAP socket from `BT_CONNECT` to
/// `BT_CONNECTED` (or fails into `BT_CLOSED`).
///
/// `bluer::l2cap::Stream::connect` creates the `AsyncFd` before `connect(2)`, and `bt_sock_poll()`
/// reports `POLLOUT` even while unconnected, so `connect` can return with `SO_ERROR == 0` while
/// `sk_state` is still `BT_CONNECT`. `getpeername()` also returns `Ok` during `BT_CONNECT`,
/// whereas `BT_SNDMTU` returns `ENOTCONN` until `BT_CONNECTED`, and `getpeername()` switches to
/// `Err(NotConnected)` if setup aborts into `BT_CLOSED`.
async fn wait_le_connected(stream: &bluer::l2cap::Stream) -> Result<()> {
    wait_until_le_connected(
        || stream.as_ref().send_mtu(),
        || stream.peer_addr().map(|_| ()),
        || async {
            let mut byte = [0_u8; 1];
            match tokio::time::timeout(CONNECT_ERROR_PEEK_TIMEOUT, stream.peek(&mut byte)).await {
                Ok(Err(err)) => Some(err),
                _ => None,
            }
        },
        CONNECT_POLL_INTERVAL,
    )
    .await
}

async fn wait_until_le_connected<M, P, E, EFut>(
    mut send_mtu: M,
    mut peer_addr: P,
    mut read_error: E,
    poll_interval: Duration,
) -> Result<()>
where
    M: FnMut() -> std::io::Result<u16>,
    P: FnMut() -> std::io::Result<()>,
    E: FnMut() -> EFut,
    EFut: std::future::Future<Output = Option<std::io::Error>>,
{
    loop {
        match send_mtu() {
            Ok(_) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotConnected => {
                if peer_addr().is_err() {
                    if let Some(os_err) = read_error().await {
                        return Err(os_err).context("BLE L2CAP channel failed during setup");
                    }
                    return Err(err).context("BLE L2CAP channel closed during setup");
                }
                tokio::time::sleep(poll_interval).await;
            }
            Err(err) => return Err(err).context("query BLE L2CAP send MTU"),
        }
    }
}

async fn advertised_channel(
    adapter: &bluer::Adapter,
    change: bluer::AdapterEvent,
    peer: Option<bluer::Address>,
    service: uuid::Uuid,
) -> Result<Option<L2capAddr>> {
    let bluer::AdapterEvent::DeviceAdded(address) = change else {
        return Ok(None);
    };
    if peer.is_some_and(|wanted| wanted != address) {
        return Ok(None);
    }
    let device = adapter.device(address)?;
    let data = device.service_data().await?.unwrap_or_default();
    let psm = if let Some(bytes) = data.get(&service) {
        crate::psm_from_service_data(bytes)
    } else {
        device
            .name()
            .await?
            .as_deref()
            .and_then(crate::psm_from_name)
    };
    match psm {
        Some(psm) => Ok(Some(L2capAddr::new(
            address,
            device.address_type().await?,
            psm,
        ))),
        None => Ok(None),
    }
}

/// The clock the cooldowns use: tokio's, so tests with paused time advance it too.
fn std_now() -> std::time::Instant {
    tokio::time::Instant::now().into_std()
}

/// Advertisers seen during one scan (newest last, at most [`MAX_CANDIDATES`]) and the one
/// being dialled.
struct Candidates<T> {
    seen: Vec<T>,
    current: Option<T>,
}

impl<T> Default for Candidates<T> {
    fn default() -> Self {
        Self {
            seen: Vec::new(),
            current: None,
        }
    }
}

impl<T: Clone + Eq + std::hash::Hash> Candidates<T> {
    fn saw(&mut self, value: T) {
        self.seen.retain(|seen| *seen != value);
        self.seen.push(value);
        if self.seen.len() > MAX_CANDIDATES {
            self.seen.remove(0);
        }
    }

    /// The newest advertiser that is not paused; when every one is paused, the one whose pause
    /// ends first, so a lone peer (a restarted server, a changed channel) is still retried at
    /// the normal pace (review B-3, S-20).
    fn best(&self, cooldowns: &mut Cooldowns<T>, now: std::time::Instant) -> Option<T> {
        let mut soonest: Option<(std::time::Duration, &T)> = None;
        for value in self.seen.iter().rev() {
            if cooldowns.connected(value) {
                continue;
            }
            match cooldowns.remaining(value, now) {
                None => return Some(value.clone()),
                Some(left) => {
                    // Ties go to the older advertiser (newest is checked first).
                    if soonest.is_none_or(|(best, _)| left <= best) {
                        soonest = Some((left, value));
                    }
                }
            }
        }
        soonest.map(|(_, value)| value.clone())
    }
}

/// Own discovery until a dial succeeds. A changed target is tried immediately; an unchanged
/// target can retry after a transient failure without another event. An advertiser whose
/// details could not be read is skipped, not fatal (review B-1, S-19); the event names no
/// device, because BlueZ errors carry its address. A failed dial pauses its advertiser, and
/// a paused advertiser is passed over while another candidate is not paused (review B-3,
/// S-20).
async fn dial_while_discovering<T, L, S, D, F>(
    updates: S,
    candidates: &mut Candidates<T>,
    cooldowns: &mut Cooldowns<T>,
    mut dial: D,
    retry: std::time::Duration,
    events: &bridge::Events,
) -> Result<(L, T)>
where
    T: Clone + Eq + std::hash::Hash,
    S: futures::Stream<Item = Result<T>>,
    D: FnMut(T) -> F,
    F: std::future::Future<Output = Result<L>>,
{
    use futures::{StreamExt, pin_mut};
    use tokio::time::{Instant, sleep_until};
    pin_mut!(updates);
    let mut retry_at = if candidates.current.is_some() {
        candidates.current = candidates.best(cooldowns, std_now());
        Instant::now() + retry
    } else {
        Instant::now()
    };
    loop {
        tokio::select! {
            update = updates.next() => {
                let value = match update.context("Bluetooth discovery ended")? {
                    Ok(value) => value,
                    Err(_) => {
                        events("advertiser_skipped", serde_json::json!({"reason": "unreadable"}));
                        continue;
                    }
                };
                candidates.saw(value.clone());
                let best = candidates.best(cooldowns, std_now());
                if best.as_ref() != Some(&value)
                    && let Some(left) = cooldowns.remaining(&value, std_now())
                {
                    events("peer_skipped", serde_json::json!({"seconds_left": left.as_secs()}));
                }
                if best != candidates.current {
                    candidates.current = best;
                    retry_at = Instant::now();
                }
            }
            // BlueZ may never repeat the advertisement after serve disconnects.
            _ = sleep_until(retry_at), if !candidates.seen.is_empty() => {
                let Some(target) = candidates.best(cooldowns, std_now()) else {
                    retry_at = Instant::now() + RECHECK;
                    continue;
                };
                if let Ok(link) = dial(target.clone()).await {
                    return Ok((link, target));
                }
                if cooldowns.link_ended(&target, None, std_now()) {
                    events("peer_paused", serde_json::json!({"seconds": COOLDOWN.as_secs()}));
                }
                candidates.current = candidates.best(cooldowns, std_now());
                retry_at = Instant::now() + retry;
            }
        }
    }
}

type RunningLink = std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>;

/// Keep the same scan across channels that open and immediately fail. Linux
/// can report writable/getpeername before an asynchronous refusal arrives.
/// A stable channel releases discovery after the normal two-second I/O bound.
async fn establish_link<T, L, S, D, F>(
    updates: S,
    mut dial: D,
    retry: std::time::Duration,
    link_target: bridge::LinkTarget,
    events: bridge::Events,
    cooldowns: &mut Cooldowns<T>,
) -> Result<(RunningLink, T, std::time::Instant)>
where
    T: Clone + Eq + std::hash::Hash,
    L: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
    S: futures::Stream<Item = Result<T>>,
    D: FnMut(T) -> F,
    F: std::future::Future<Output = Result<L>>,
{
    use futures::pin_mut;
    pin_mut!(updates);
    let mut candidates = Candidates::default();
    loop {
        let (link, selected) = dial_while_discovering(
            &mut updates,
            &mut candidates,
            cooldowns,
            &mut dial,
            retry,
            &events,
        )
        .await?;
        let opened = std_now();
        let mut running: RunningLink = Box::pin(bridge::run_target(
            link,
            link_target.clone(),
            events.clone(),
        ));
        tokio::select! {
            result = &mut running => {
                // Ended at once: keep scanning and retry, even after an error such as a
                // loopback port another process took (review B-1, S-19).
                if let Err(error) = result {
                    events("link_failed", serde_json::json!({"error": format!("{error:#}")}));
                }
                if cooldowns.finished(&selected, opened, std_now(), other_link(&link_target, || {}).await) {
                    events("peer_paused", serde_json::json!({"seconds": COOLDOWN.as_secs()}));
                }
            }
            _ = tokio::time::sleep(bridge::IO_TIMEOUT) => return Ok((running, selected, opened)),
        }
    }
}

/// Whether an `accept` error is passing (pause and continue) or means the listener is
/// broken (security review B-2, PENDING S-19; the node's S-1 rule). Only a bad descriptor,
/// a bad address, an invalid argument or a non-socket is fatal (Linux error numbers).
fn accept_error_is_fatal(error: &std::io::Error) -> bool {
    const EBADF: i32 = 9;
    const EFAULT: i32 = 14;
    const EINVAL: i32 = 22;
    const ENOTSOCK: i32 = 88;
    matches!(
        error.raw_os_error(),
        Some(EBADF | EFAULT | EINVAL | ENOTSOCK)
    )
}

/// One `accept` result for `serve`: the link, `None` after a short pause for a passing
/// error (one `accept_error` event per run of failures), or an error when the listener
/// is broken.
async fn accept_outcome<T>(
    result: std::io::Result<T>,
    failing: &mut bool,
    events: &bridge::Events,
) -> Result<Option<T>> {
    match result {
        Ok(link) => {
            *failing = false;
            Ok(Some(link))
        }
        Err(error) if accept_error_is_fatal(&error) => Err(error).context("accept L2CAP link"),
        Err(error) => {
            if !*failing {
                events(
                    "accept_error",
                    serde_json::json!({"error": error.to_string()}),
                );
            }
            *failing = true;
            tokio::time::sleep(ACCEPT_ERROR_BACKOFF).await;
            Ok(None)
        }
    }
}

pub async fn serve(targets: bridge::ServeTargets, events: bridge::Events) -> Result<()> {
    targets.validate()?;
    let service: uuid::Uuid = SERVICE_UUID.parse()?;
    let psm_char: uuid::Uuid = PSM_CHARACTERISTIC_UUID.parse()?;
    let session = bluer::Session::new().await.context("connect to BlueZ")?;
    let adapter = session
        .default_adapter()
        .await
        .context("no Bluetooth adapter")?;
    ensure!(
        adapter.is_powered().await?,
        "Bluetooth adapter is off; Pathweft does not turn it on"
    );
    let listener = StreamListener::bind(L2capAddr::new(
        adapter.address().await?,
        adapter.address_type().await?,
        0,
    ))
    .await
    .context("open LE L2CAP listener")?;
    let psm = listener.as_ref().local_addr()?.psm;

    let app = Application {
        services: vec![Service {
            uuid: service,
            primary: true,
            characteristics: vec![Characteristic {
                uuid: psm_char,
                read: Some(CharacteristicRead {
                    read: true,
                    fun: Box::new(move |_| async move { Ok(psm.to_le_bytes().to_vec()) }.boxed()),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let _gatt = adapter
        .serve_gatt_application(app)
        .await
        .context("register GATT service")?;
    let name = advertised_name(psm);
    let _advertisement = adapter
        .advertise(Advertisement {
            service_uuids: BTreeSet::from([service]),
            local_name: Some(name.clone()),
            discoverable: Some(true),
            ..Default::default()
        })
        .await
        .context("start advertising")?;
    events(
        "advertising",
        serde_json::json!({ "service": SERVICE_UUID, "name": name, "psm": psm }),
    );

    let mut links: tokio::task::JoinSet<(u64, usize, Result<()>)> = tokio::task::JoinSet::new();
    let mut occupied = BTreeSet::new();
    let mut next_id = 0_u64;
    let mut failing = false;
    loop {
        // Reap finished tasks before assigning a reconnecting neighbour a slot.
        while let Some(result) = links.try_join_next() {
            let (id, slot_index, outcome) = result.context("BLE bridge task panicked")?;
            occupied.remove(&slot_index);
            let mut details = serde_json::json!({
                "id": id,
                "error": outcome.err().map(|e: anyhow::Error| format!("{e:#}")),
            });
            targets.attach_event_fields(slot_index, &mut details);
            events("channel_closed", details);
        }
        tokio::select! {
            accepted = listener.accept() => {
                let Some((stream, peer)) = accept_outcome(accepted, &mut failing, &events).await?
                else {
                    continue;
                };
                let Some(slot_index) = (0..targets.len()).find(|idx| !occupied.contains(idx)) else {
                    drop(stream);
                    events("channel_rejected", serde_json::json!({"reason":"link limit"}));
                    continue;
                };
                occupied.insert(slot_index);
                next_id = next_id.checked_add(1).context("channel id exhausted")?;
                let id = next_id;
                let mut accepted_details = serde_json::json!({
                    "id": id,
                    "peer_type": format!("{:?}", peer.addr_type),
                });
                targets.attach_event_fields(slot_index, &mut accepted_details);
                events("link_accepted", accepted_details);
                let sink = events.clone();
                let event_targets = targets.clone();
                let link_events: bridge::Events = std::sync::Arc::new(move |event, mut details| {
                    details["channel_id"] = serde_json::json!(id);
                    event_targets.attach_event_fields(slot_index, &mut details);
                    sink(event, details);
                });
                let link_target = targets.target_for(slot_index);
                links.spawn(async move {
                    (id, slot_index, bridge::run_target(stream, link_target, link_events).await)
                });
            }
            completed = links.join_next(), if !links.is_empty() => {
                let (id, slot_index, outcome) = completed.unwrap().context("BLE bridge task panicked")?;
                occupied.remove(&slot_index);
                let mut details = serde_json::json!({
                    "id": id,
                    "error": outcome.err().map(|e: anyhow::Error| format!("{e:#}")),
                });
                targets.attach_event_fields(slot_index, &mut details);
                events("channel_closed", details);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::{
        sync::mpsc,
        time::{Duration, timeout},
    };

    struct Discovery(Arc<AtomicBool>);
    impl Drop for Discovery {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    fn no_events() -> bridge::Events {
        Arc::new(|_, _| {})
    }

    fn recording(seen: &Arc<std::sync::Mutex<Vec<String>>>) -> bridge::Events {
        let seen = seen.clone();
        Arc::new(move |event, _| seen.lock().unwrap().push(event.to_owned()))
    }

    #[tokio::test(start_paused = true)]
    async fn even_a_lone_connected_advertiser_waits_until_serve_disconnects() {
        let (stop, other) = tokio::sync::oneshot::channel();
        let mut pauses = Cooldowns::default();
        let now = std_now();
        assert!(!pauses.finished(&128, now, now, Some(other)));
        let mut candidates = Candidates::default();
        candidates.saw(129);
        candidates.saw(128);
        assert_eq!(candidates.best(&mut pauses, now), Some(129));
        let (tx, rx) = mpsc::channel(1);
        tx.send(128).await.unwrap();
        let events = no_events();
        let mut scan = Candidates::default();
        let dial = dial_while_discovering(
            updates(rx, Discovery(Arc::new(AtomicBool::new(false)))),
            &mut scan,
            &mut pauses,
            |peer| async move { Ok(peer) },
            Duration::from_secs(1),
            &events,
        );
        tokio::pin!(dial);
        assert!(timeout(COOLDOWN * 2, &mut dial).await.is_err());
        drop(stop);
        assert_eq!(
            timeout(RECHECK * 2, dial).await.unwrap().unwrap(),
            (128, 128)
        );
    }

    /// Security review B-2 (S-19): passing `accept` errors pause and continue with one event
    /// per run of failures; a broken listener still ends `serve`.
    #[tokio::test(start_paused = true)]
    async fn accept_errors_pause_unless_the_listener_is_broken() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let events = recording(&seen);
        let mut failing = false;
        for errno in [24, 23, 12, 103] {
            // EMFILE, ENFILE, ENOMEM, ECONNABORTED
            let started = tokio::time::Instant::now();
            let outcome: Option<u8> = accept_outcome(
                Err(std::io::Error::from_raw_os_error(errno)),
                &mut failing,
                &events,
            )
            .await
            .unwrap();
            assert!(outcome.is_none());
            assert!(started.elapsed() >= ACCEPT_ERROR_BACKOFF);
        }
        assert_eq!(*seen.lock().unwrap(), ["accept_error"]);
        assert_eq!(
            accept_outcome(Ok(7_u8), &mut failing, &events)
                .await
                .unwrap(),
            Some(7)
        );
        assert!(!failing);
        for errno in [9, 14, 22, 88] {
            // EBADF, EFAULT, EINVAL, ENOTSOCK
            let outcome: Result<Option<u8>> = accept_outcome(
                Err(std::io::Error::from_raw_os_error(errno)),
                &mut failing,
                &events,
            )
            .await;
            assert!(outcome.is_err(), "errno {errno} must end serve");
        }
    }

    fn updates(
        rx: mpsc::Receiver<u16>,
        discovery: Discovery,
    ) -> impl futures::Stream<Item = Result<u16>> {
        futures::stream::unfold((rx, discovery), |(mut rx, discovery)| async move {
            rx.recv().await.map(|value| (Ok(value), (rx, discovery)))
        })
    }

    #[tokio::test(start_paused = true)]
    async fn changed_channel_is_learned_while_the_same_discovery_stays_active() {
        let (tx, rx) = mpsc::channel(4);
        tx.send(128).await.unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let mut attempts = Vec::new();
        let result = timeout(
            Duration::from_secs(2),
            dial_while_discovering(
                updates(rx, Discovery(closed.clone())),
                &mut Candidates::default(),
                &mut Cooldowns::default(),
                |psm| {
                    attempts.push(psm);
                    assert!(
                        !closed.load(Ordering::SeqCst),
                        "discovery ended before the dial"
                    );
                    let tx = tx.clone();
                    async move {
                        if psm == 128 {
                            tx.send(129).await.unwrap();
                            anyhow::bail!("cached channel closed");
                        }
                        Ok(psm)
                    }
                },
                Duration::from_secs(60),
                &no_events(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result, (129, 129));
        assert_eq!(attempts, [128, 129]);
        assert!(
            closed.load(Ordering::SeqCst),
            "successful dial must release discovery"
        );
    }

    /// Security review B-3 (S-20): a real advertiser seen first fails once, then a decoy that
    /// always fails appears. Without cooldowns the central dialled only the newest advertiser,
    /// the decoy, forever; now the paused decoy is passed over and the real peer is retried.
    #[tokio::test(start_paused = true)]
    async fn a_failing_decoy_does_not_shut_out_an_earlier_real_peer() {
        let (tx, rx) = mpsc::channel(4);
        tx.send(128).await.unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut attempts = Vec::new();
        let result = timeout(
            Duration::from_secs(30),
            dial_while_discovering(
                updates(rx, Discovery(closed.clone())),
                &mut Candidates::default(),
                &mut Cooldowns::default(),
                |psm| {
                    attempts.push(psm);
                    let first_real_try =
                        psm == 128 && attempts.iter().filter(|p| **p == 128).count() == 1;
                    let tx = tx.clone();
                    async move {
                        if psm != 128 {
                            anyhow::bail!("decoy refuses");
                        }
                        if first_real_try {
                            tx.send(200).await.unwrap();
                            anyhow::bail!("transient failure");
                        }
                        Ok(psm)
                    }
                },
                Duration::from_secs(1),
                &recording(&seen),
            ),
        )
        .await
        .expect("the real peer must be reached")
        .unwrap();
        assert_eq!(result, (128, 128));
        assert_eq!(attempts, [128, 200, 128]);
        assert_eq!(
            seen.lock()
                .unwrap()
                .iter()
                .filter(|event| *event == "peer_paused")
                .count(),
            2
        );
    }

    /// A lone advertiser that fails is still retried at the normal pace (a restarting server),
    /// not after the 60 s pause.
    #[tokio::test(start_paused = true)]
    async fn a_lone_failing_advertiser_is_still_retried_every_second() {
        let (tx, rx) = mpsc::channel(4);
        tx.send(128).await.unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let mut attempts = 0;
        let started = tokio::time::Instant::now();
        let result = timeout(
            Duration::from_secs(30),
            dial_while_discovering(
                updates(rx, Discovery(closed.clone())),
                &mut Candidates::default(),
                &mut Cooldowns::default(),
                |psm| {
                    attempts += 1;
                    let fail = attempts <= 5;
                    async move {
                        if fail {
                            anyhow::bail!("server restarting");
                        }
                        Ok(psm)
                    }
                },
                Duration::from_secs(1),
                &no_events(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result, (128, 128));
        assert_eq!(attempts, 6);
        assert!(started.elapsed() < Duration::from_secs(10));
        drop(tx);
    }

    #[tokio::test(start_paused = true)]
    async fn unchanged_channel_retries_after_a_transient_failure_without_another_event() {
        let (tx, rx) = mpsc::channel(4);
        tx.send(128).await.unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let mut attempts = 0;
        let result = timeout(
            Duration::from_secs(2),
            dial_while_discovering(
                updates(rx, Discovery(closed.clone())),
                &mut Candidates::default(),
                &mut Cooldowns::default(),
                |psm| {
                    attempts += 1;
                    let first = attempts == 1;
                    async move {
                        if first {
                            anyhow::bail!("transient failure");
                        }
                        Ok(psm)
                    }
                },
                Duration::from_secs(1),
                &no_events(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result, (128, 128));
        assert_eq!(attempts, 2);
        assert!(closed.load(Ordering::SeqCst));
        drop(tx);
    }

    #[tokio::test(start_paused = true)]
    async fn an_immediate_link_refusal_keeps_scanning_until_a_stable_replacement() {
        let (tx, rx) = mpsc::channel(4);
        tx.send(128).await.unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let (broken, gone) = tokio::io::duplex(1024);
        drop(gone);
        let (replacement, peer) = tokio::io::duplex(1024);
        let mut links = std::collections::VecDeque::from([broken, replacement]);
        let mut attempts = Vec::new();
        let node = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = local.local_addr().unwrap();
        drop(local);
        let events: bridge::Events = std::sync::Arc::new(move |event, _| {
            if event == "link_down" {
                tx.try_send(129).unwrap();
            }
        });
        let running = tokio::time::timeout(
            Duration::from_secs(5),
            establish_link(
                updates(rx, Discovery(closed.clone())),
                |psm| {
                    assert!(!closed.load(Ordering::SeqCst));
                    attempts.push(psm);
                    std::future::ready(Ok(links
                        .pop_front()
                        .expect("unexpected retry of cached channel")))
                },
                Duration::from_secs(1),
                bridge::LinkTarget::Legacy {
                    local: address,
                    node: node.local_addr().unwrap(),
                },
                events,
                &mut Cooldowns::default(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(attempts, [128, 129]);
        assert!(
            closed.load(Ordering::SeqCst),
            "stable link should stop discovery"
        );
        drop(running);
        drop(peer);
        assert!(tokio::net::TcpStream::connect(address).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn raw_pipe_immediate_refusal_keeps_scanning_until_a_stable_replacement() {
        let dir = crate::tests::TempSocketDir::new();
        let sock = dir.path("adapter.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let (tx, rx) = mpsc::channel(4);
        tx.send(128).await.unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let (broken, gone) = tokio::io::duplex(1024);
        drop(gone);
        let (replacement, peer) = tokio::io::duplex(1024);
        let mut links = std::collections::VecDeque::from([broken, replacement]);
        let mut attempts = Vec::new();
        let events: bridge::Events = std::sync::Arc::new(move |event, _| {
            if event == "link_down" {
                tx.try_send(129).unwrap();
            }
        });
        let accept_task = tokio::spawn(async move {
            let mut accepted = Vec::new();
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            accepted.push(listener.accept().await.unwrap().0);
            let (mut query, _) = listener.accept().await.unwrap();
            let mut bytes = vec![0; query.read_u32().await.unwrap() as usize];
            query.read_exact(&mut bytes).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["ended"],
                "ble-0"
            );
            let reply = br#"{"also_on":null}"#;
            query.write_u32(reply.len() as u32).await.unwrap();
            query.write_all(reply).await.unwrap();
            accepted.push(listener.accept().await.unwrap().0);
            accepted
        });
        let running = tokio::time::timeout(
            Duration::from_secs(5),
            establish_link(
                updates(rx, Discovery(closed.clone())),
                |psm| {
                    assert!(!closed.load(Ordering::SeqCst));
                    attempts.push(psm);
                    std::future::ready(Ok(links
                        .pop_front()
                        .expect("unexpected retry of cached channel")))
                },
                Duration::from_secs(1),
                bridge::LinkTarget::RawPipe(bridge::RawPipeConfig {
                    socket: sock.clone(),
                    role: bridge::AdapterRole::Initiator,
                    slot: "ble-0".into(),
                    expected_peer: None,
                }),
                events,
                &mut Cooldowns::default(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(attempts, [128, 129]);
        assert!(
            closed.load(Ordering::SeqCst),
            "stable raw-pipe link should stop discovery"
        );
        drop(running);
        drop(peer);
        let _accepted = accept_task.await.unwrap();
    }

    /// Security review B-1 (23 Nov 2026): one advertiser whose properties cannot be read (for
    /// example a device BlueZ removed before the central asked about it) must not end the scan.
    #[tokio::test(start_paused = true)]
    async fn one_unreadable_advertiser_does_not_end_the_scan() {
        use futures::StreamExt;
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let updates = futures::stream::iter([
            Err(anyhow::anyhow!("org.freedesktop.DBus.Error.UnknownObject")),
            Ok(128_u16),
        ])
        .chain(futures::stream::pending());
        let result = timeout(
            Duration::from_secs(5),
            dial_while_discovering(
                updates,
                &mut Candidates::default(),
                &mut Cooldowns::default(),
                |psm| async move { Ok(psm) },
                Duration::from_secs(1),
                &recording(&seen),
            ),
        )
        .await
        .expect("the scan must keep going");
        assert_eq!(result.unwrap(), (128, 128));
        assert_eq!(*seen.lock().unwrap(), ["advertiser_skipped"]);
    }

    /// Security review B-1: a link whose local loopback port is taken (S-8: any local process can
    /// bind it while the link is down) must not end the central; it keeps scanning and retries.
    #[tokio::test(start_paused = true)]
    async fn a_taken_local_port_does_not_end_the_central() {
        let squatter = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let taken = squatter.local_addr().unwrap();
        let node = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (tx, rx) = mpsc::channel(4);
        tx.send(128).await.unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut peers = Vec::new();
        let outcome = timeout(
            Duration::from_secs(10),
            establish_link(
                updates(rx, Discovery(closed.clone())),
                |_psm| {
                    let (link, peer) = tokio::io::duplex(1024);
                    peers.push(peer);
                    std::future::ready(Ok(link))
                },
                Duration::from_secs(1),
                bridge::LinkTarget::Legacy {
                    local: taken,
                    node: node.local_addr().unwrap(),
                },
                recording(&seen),
                &mut Cooldowns::default(),
            ),
        )
        .await;
        assert!(
            outcome.is_err(),
            "the central must still be running (retrying), not return: {:?}",
            outcome.map(|result| result.map(|_| ()))
        );
        assert!(
            peers.len() >= 2,
            "it retried the link: {} dials",
            peers.len()
        );
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .any(|event| event == "link_failed")
        );
        drop(tx);
    }

    #[tokio::test(start_paused = true)]
    async fn wait_until_le_connected_polls_through_bt_connect_until_send_mtu_is_ready() {
        let mut send_calls = 0usize;
        let mut peer_calls = 0usize;
        let result = wait_until_le_connected(
            || {
                send_calls += 1;
                if send_calls <= 3 {
                    Err(std::io::Error::from(std::io::ErrorKind::NotConnected))
                } else {
                    Ok(2048)
                }
            },
            || {
                peer_calls += 1;
                Ok(())
            },
            || async { panic!("read_error must not be called while peer_addr is still Ok") },
            Duration::from_millis(25),
        )
        .await;
        assert!(result.is_ok(), "unexpected error: {result:?}");
        assert_eq!(send_calls, 4);
        assert_eq!(peer_calls, 3);
    }

    #[tokio::test(start_paused = true)]
    async fn wait_until_le_connected_fails_immediately_when_peer_drops_into_bt_closed() {
        let mut send_calls = 0usize;
        let mut peer_calls = 0usize;
        let mut read_err_calls = 0usize;
        let result = wait_until_le_connected(
            || {
                send_calls += 1;
                Err(std::io::Error::from(std::io::ErrorKind::NotConnected))
            },
            || {
                peer_calls += 1;
                if peer_calls == 1 {
                    Ok(())
                } else {
                    Err(std::io::Error::from(std::io::ErrorKind::NotConnected))
                }
            },
            || {
                read_err_calls += 1;
                async { Some(std::io::Error::from(std::io::ErrorKind::ConnectionRefused)) }
            },
            Duration::from_millis(25),
        )
        .await;
        let err = result.expect_err("closed setup must fail");
        assert!(
            err.chain().any(|cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io_err| io_err.kind() == std::io::ErrorKind::ConnectionRefused)
            }),
            "expected ConnectionRefused in error chain, got: {err:#}"
        );
        assert_eq!(send_calls, 2);
        assert_eq!(peer_calls, 2);
        assert_eq!(read_err_calls, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn wait_until_le_connected_propagates_unexpected_send_mtu_error() {
        let mut send_calls = 0usize;
        let mut peer_calls = 0usize;
        let result = wait_until_le_connected(
            || {
                send_calls += 1;
                Err(std::io::Error::from(std::io::ErrorKind::InvalidInput))
            },
            || {
                peer_calls += 1;
                Ok(())
            },
            || async { None },
            Duration::from_millis(25),
        )
        .await;
        let err = result.expect_err("unexpected send_mtu error must propagate");
        assert!(
            err.chain().any(|cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io_err| io_err.kind() == std::io::ErrorKind::InvalidInput)
            }),
            "expected InvalidInput in error chain, got: {err:#}"
        );
        assert_eq!(send_calls, 1);
        assert_eq!(peer_calls, 0);
    }
}
