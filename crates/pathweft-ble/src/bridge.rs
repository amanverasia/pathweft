//! Platform-independent link bridge between one radio link (e.g. an LE L2CAP
//! channel) and the local Pathweft node.
//!
//! Supports two modes:
//! * Legacy loopback mode (`run` / `spawn_callback_link`): parses and forwards
//!   length-prefixed frames over `--local` and `--node` loopback TCP sockets.
//! * Protected raw-pipe mode (`run_raw_pipe` / `run_target` / `spawn_callback_target`):
//!   connects to `pathweft-node`'s private `0600` Unix `adapter_socket`, writes
//!   one strict `AdapterAttach` v1 JSON header, then copies raw stream bytes
//!   bidirectionally without framing or parsing them.

use anyhow::{Context, Result, bail, ensure};
use std::{io, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream, UnixStream},
    sync::{Mutex, mpsc, oneshot, watch},
    task::JoinSet,
    time::timeout,
};

/// Must match `pathweft_node::wire::MAX_FRAME_BYTES`.
pub const MAX_FRAME_BYTES: usize = 32 * 1024;
/// Same per-operation bound the node uses for its own network I/O.
pub const IO_TIMEOUT: Duration = Duration::from_secs(2);
/// Write-stall watchdog bound for slower BLE links (matches node `BLE_HANDSHAKE_TIMEOUT`).
pub const RADIO_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Adapter attach header protocol version expected by `pathweft-node`.
pub const ADAPTER_PROTOCOL_VERSION: u8 = 1;
/// Maximum serialized JSON bytes for an `AdapterAttach` header.
pub const MAX_ATTACH_HEADER_BYTES: usize = 1024;
const RAW_PIPE_CHUNK_BYTES: usize = 8192;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_LOCAL_HANDLERS: usize = 32;
const INBOUND_QUEUE: usize = 32;

/// Validate a logical adapter slot identifier (`1..=64` printable non-whitespace ASCII bytes).
pub fn validate_slot(slot: &str) -> Result<()> {
    ensure!(
        (1..=64).contains(&slot.len()) && slot.bytes().all(|b| (0x21..=0x7e).contains(&b)),
        "adapter slot must be 1..=64 printable ASCII non-whitespace characters"
    );
    Ok(())
}

/// Validate a 128-character lowercase hex Identity v2 `PublicKey` string (`enc || sign`).
pub fn validate_expected_peer(peer: &str) -> Result<()> {
    ensure!(
        peer.len() == 128
            && peer
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "expected_peer must be 128 lowercase hex characters"
    );
    ensure!(
        !peer[..64].bytes().all(|b| b == b'0') && !peer[64..].bytes().all(|b| b == b'0'),
        "expected_peer must not have an all-zero encryption or signing key"
    );
    Ok(())
}

/// Protected-link handshake role taken by this adapter connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdapterRole {
    Initiator,
    Responder,
}

impl AdapterRole {
    /// Wire JSON string expected by `pathweft_node::AdapterRole`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Initiator => "initiator",
            Self::Responder => "responder",
        }
    }
}

/// Parameters for attaching a single raw-pipe radio link to `pathweft-node`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawPipeConfig {
    pub socket: PathBuf,
    pub role: AdapterRole,
    pub slot: String,
    pub expected_peer: Option<String>,
}

impl RawPipeConfig {
    /// Validate socket path, slot name, and optional pinned peer key.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.socket.as_os_str().is_empty(),
            "adapter socket path must not be empty"
        );
        validate_slot(&self.slot)?;
        if let Some(peer) = &self.expected_peer {
            validate_expected_peer(peer)?;
        }
        Ok(())
    }

    /// Encode the strict JSON `AdapterAttach` v1 header bytes for `adapter_socket`.
    pub fn attach_header_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut map = serde_json::Map::new();
        map.insert(
            "adapter".into(),
            serde_json::json!(ADAPTER_PROTOCOL_VERSION),
        );
        map.insert("role".into(), serde_json::json!(self.role.as_str()));
        map.insert("kind".into(), serde_json::json!("ble"));
        map.insert("slot".into(), serde_json::json!(&self.slot));
        if let Some(peer) = &self.expected_peer {
            map.insert("expected_peer".into(), serde_json::json!(peer));
        }
        let bytes = serde_json::to_vec(&serde_json::Value::Object(map))?;
        ensure!(
            (1..=MAX_ATTACH_HEADER_BYTES).contains(&bytes.len()),
            "attach header size {} exceeds {MAX_ATTACH_HEADER_BYTES}",
            bytes.len()
        );
        Ok(bytes)
    }
}

/// Destination configuration for a single BLE link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    Legacy { local: SocketAddr, node: SocketAddr },
    RawPipe(RawPipeConfig),
}

impl LinkTarget {
    /// Validate loopback constraints or raw-pipe configuration.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Legacy { local, node } => {
                loopback(*local)?;
                loopback(*node)?;
                Ok(())
            }
            Self::RawPipe(cfg) => cfg.validate(),
        }
    }
}

/// Destination pool for an advertising BLE server accepting up to two links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServeTargets {
    Legacy {
        locals: Vec<SocketAddr>,
        node: SocketAddr,
    },
    RawPipe {
        socket: PathBuf,
        slots: Vec<String>,
        expected_peer: Option<String>,
    },
}

impl ServeTargets {
    /// Validate server slot/port count, distinctness, loopback bounds, or raw-pipe fields.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Legacy { locals, node } => {
                ensure!(
                    (1..=2).contains(&locals.len()),
                    "provide one or two --local ports"
                );
                ensure!(
                    locals.iter().all(|p| p.ip().is_loopback() && p.port() != 0),
                    "local ports must be fixed loopback ports"
                );
                ensure!(
                    locals.len() == 1 || locals[0] != locals[1],
                    "local ports must be distinct"
                );
                loopback(*node)?;
                Ok(())
            }
            Self::RawPipe {
                socket,
                slots,
                expected_peer,
            } => {
                ensure!(
                    !socket.as_os_str().is_empty(),
                    "adapter socket path must not be empty"
                );
                ensure!(
                    (1..=2).contains(&slots.len()),
                    "provide one or two --slot values"
                );
                for slot in slots {
                    validate_slot(slot)?;
                }
                ensure!(
                    slots.len() == 1 || slots[0] != slots[1],
                    "slots must be distinct"
                );
                if let Some(peer) = expected_peer {
                    validate_expected_peer(peer)?;
                }
                Ok(())
            }
        }
    }

    /// Number of concurrent link slots configured for the server.
    pub fn len(&self) -> usize {
        match self {
            Self::Legacy { locals, .. } => locals.len(),
            Self::RawPipe { slots, .. } => slots.len(),
        }
    }

    /// True if zero link slots are configured.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Build the `LinkTarget` for slot `index`.
    pub fn target_for(&self, index: usize) -> LinkTarget {
        match self {
            Self::Legacy { locals, node } => LinkTarget::Legacy {
                local: locals[index],
                node: *node,
            },
            Self::RawPipe {
                socket,
                slots,
                expected_peer,
            } => LinkTarget::RawPipe(RawPipeConfig {
                socket: socket.clone(),
                role: AdapterRole::Responder,
                slot: slots[index].clone(),
                expected_peer: expected_peer.clone(),
            }),
        }
    }

    /// Populate event JSON details with `"local"` or `"slot"` for slot `index`.
    pub fn attach_event_fields(&self, index: usize, details: &mut serde_json::Value) {
        match self {
            Self::Legacy { locals, .. } => {
                details["local"] = serde_json::json!(locals[index]);
            }
            Self::RawPipe { slots, .. } => {
                details["slot"] = serde_json::json!(slots[index]);
            }
        }
    }
}

/// Read one length-prefixed frame body. `Ok(None)` means a clean end of stream
/// before a new frame started.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<Vec<u8>>> {
    let mut prefix = [0_u8; 4];
    match reader.read_exact(&mut prefix[..1]).await {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error).context("read frame length"),
    }
    reader
        .read_exact(&mut prefix[1..])
        .await
        .context("read frame length")?;
    let length = u32::from_be_bytes(prefix) as usize;
    ensure!(
        (1..=MAX_FRAME_BYTES).contains(&length),
        "frame length {length} outside 1..{MAX_FRAME_BYTES} bytes"
    );
    let mut body = vec![0_u8; length];
    reader
        .read_exact(&mut body)
        .await
        .context("read frame body")?;
    Ok(Some(body))
}

pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, body: &[u8]) -> Result<()> {
    ensure!(
        (1..=MAX_FRAME_BYTES).contains(&body.len()),
        "outgoing frame size outside limits"
    );
    writer.write_all(&(body.len() as u32).to_be_bytes()).await?;
    writer.write_all(body).await?;
    writer.flush().await?;
    Ok(())
}

/// Bridge events, reported as `(event, details)`.
pub type Events = Arc<dyn Fn(&str, serde_json::Value) + Send + Sync>;

/// Run the bridge until the link closes or fails. Returns an error only if the
/// local listener cannot be bound; link loss is a normal return.
pub async fn run<L>(link: L, local: SocketAddr, node: SocketAddr, events: Events) -> Result<()>
where
    L: AsyncRead + AsyncWrite + Send + 'static,
{
    let listener = TcpListener::bind(local)
        .await
        .with_context(|| format!("bind local link port {local}"))?;
    events(
        "link_up",
        serde_json::json!({ "local": listener.local_addr()? }),
    );
    let (mut link_rx, link_tx) = tokio::io::split(link);
    let link_tx = Arc::new(Mutex::new(link_tx));
    let (down_tx, mut down) = watch::channel(false);
    let down_tx = Arc::new(down_tx);

    // A dedicated reader task: read_frame is not cancellation-safe, so it must
    // never sit inside a select! with other branches.
    let (inbound_tx, mut inbound) = mpsc::channel::<Vec<u8>>(INBOUND_QUEUE);
    let reader_down = down_tx.clone();
    let reader_events = events.clone();
    let mut reader = JoinSet::new();
    reader.spawn(async move {
        loop {
            match read_frame(&mut link_rx).await {
                Ok(Some(frame)) => {
                    if inbound_tx.send(frame).await.is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    reader_events(
                        "link_error",
                        serde_json::json!({ "error": format!("{error:#}") }),
                    );
                    break;
                }
            }
        }
        let _ = reader_down.send(true);
    });

    let mut inbound_jobs = JoinSet::new();
    let mut outbound_jobs = JoinSet::new();
    loop {
        while inbound_jobs.try_join_next().is_some() {}
        while outbound_jobs.try_join_next().is_some() {}
        tokio::select! {
            _ = down.changed() => break,
            frame = inbound.recv(), if inbound_jobs.len() < MAX_LOCAL_HANDLERS => {
                let Some(frame) = frame else { break };
                let events = events.clone();
                inbound_jobs.spawn(async move {
                    let bytes = frame.len();
                    let result = timeout(IO_TIMEOUT, async {
                        let mut stream = TcpStream::connect(node).await.context("connect to local node")?;
                        write_frame(&mut stream, &frame).await
                    }).await;
                    match result {
                        Ok(Ok(())) => events("inbound", serde_json::json!({ "bytes": bytes })),
                        Ok(Err(error)) => events("inbound_failed", serde_json::json!({ "error": format!("{error:#}") })),
                        Err(_) => events("inbound_failed", serde_json::json!({ "error": "local node timed out" })),
                    }
                });
            }
            accepted = listener.accept() => {
                let Ok((mut stream, _)) = accepted else { continue };
                if outbound_jobs.len() >= MAX_LOCAL_HANDLERS { continue; }
                let (link_tx, down_tx, events) = (link_tx.clone(), down_tx.clone(), events.clone());
                outbound_jobs.spawn(async move {
                    let frame = match timeout(IO_TIMEOUT, read_frame(&mut stream)).await {
                        Ok(Ok(Some(frame))) => frame,
                        Ok(Ok(None)) => return,
                        Ok(Err(error)) => {
                            events("outbound_rejected", serde_json::json!({ "error": format!("{error:#}") }));
                            return;
                        }
                        Err(_) => {
                            events("outbound_rejected", serde_json::json!({ "error": "local frame timed out" }));
                            return;
                        }
                    };
                    // BLE links are slower than local TCP; allow more time than a LAN hop.
                    // The bound includes waiting for the previous writer.
                    match timeout(IO_TIMEOUT * 5, async {
                        let mut tx = link_tx.lock().await;
                        write_frame(&mut *tx, &frame).await
                    }).await {
                        Ok(Ok(())) => events("outbound", serde_json::json!({ "bytes": frame.len() })),
                        failure => {
                            let error = match failure { Ok(Err(error)) => format!("{error:#}"), _ => "link write timed out".into() };
                            events("link_error", serde_json::json!({ "error": error }));
                            let _ = down_tx.send(true);
                        }
                    }
                });
            }
            _ = inbound_jobs.join_next(), if !inbound_jobs.is_empty() => {},
            _ = outbound_jobs.join_next(), if !outbound_jobs.is_empty() => {},
        }
    }
    drop(listener);
    reader.abort_all();
    inbound_jobs.abort_all();
    outbound_jobs.abort_all();
    while reader.join_next().await.is_some() {}
    while inbound_jobs.join_next().await.is_some() {}
    while outbound_jobs.join_next().await.is_some() {}
    events("link_down", serde_json::json!({}));
    Ok(())
}

/// Run the frame or raw-pipe bridge selected by `target`.
pub async fn run_target<L>(link: L, target: LinkTarget, events: Events) -> Result<()>
where
    L: AsyncRead + AsyncWrite + Send + 'static,
{
    match target {
        LinkTarget::Legacy { local, node } => run(link, local, node, events).await,
        LinkTarget::RawPipe(config) => run_raw_pipe(link, config, events).await,
    }
}

/// Run a protected raw-pipe bridge: connect to `config.socket`, write one
/// strict `AdapterAttach` v1 JSON header, then copy raw stream bytes in both
/// directions until either end closes, stalls, or errors.
pub async fn run_raw_pipe<L>(link: L, config: RawPipeConfig, events: Events) -> Result<()>
where
    L: AsyncRead + AsyncWrite + Send + 'static,
{
    let header = config.attach_header_bytes()?;
    let unix = match timeout(IO_TIMEOUT, async {
        let mut stream = UnixStream::connect(&config.socket)
            .await
            .with_context(|| format!("connect adapter socket {}", config.socket.display()))?;
        stream
            .write_all(&(header.len() as u32).to_be_bytes())
            .await
            .context("write adapter attach header length")?;
        stream
            .write_all(&header)
            .await
            .context("write adapter attach header")?;
        stream
            .flush()
            .await
            .context("flush adapter attach header")?;
        Ok::<_, anyhow::Error>(stream)
    })
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            events(
                "link_error",
                serde_json::json!({ "slot": config.slot, "error": format!("{error:#}") }),
            );
            events("link_down", serde_json::json!({ "slot": config.slot }));
            return Ok(());
        }
        Err(_) => {
            events(
                "link_error",
                serde_json::json!({ "slot": config.slot, "error": "adapter socket attach timed out" }),
            );
            events("link_down", serde_json::json!({ "slot": config.slot }));
            return Ok(());
        }
    };

    events(
        "link_up",
        serde_json::json!({
            "slot": config.slot,
            "role": config.role.as_str(),
            "adapter_socket": config.socket.display().to_string(),
        }),
    );

    let (mut link_rx, mut link_tx) = tokio::io::split(link);
    let (mut unix_rx, mut unix_tx) = unix.into_split();

    let radio_to_node = async {
        let mut buf = vec![0_u8; RAW_PIPE_CHUNK_BYTES];
        loop {
            let n = link_rx
                .read(&mut buf)
                .await
                .context("read from radio link")?;
            if n == 0 {
                let _ = timeout(SHUTDOWN_TIMEOUT, unix_tx.shutdown()).await;
                return Ok::<(), anyhow::Error>(());
            }
            match timeout(IO_TIMEOUT, async {
                unix_tx.write_all(&buf[..n]).await?;
                unix_tx.flush().await
            })
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => return Err(err).context("write to adapter socket"),
                Err(_) => bail!("adapter socket write timed out"),
            }
        }
    };

    let node_to_radio = async {
        let mut buf = vec![0_u8; RAW_PIPE_CHUNK_BYTES];
        loop {
            let n = unix_rx
                .read(&mut buf)
                .await
                .context("read from adapter socket")?;
            if n == 0 {
                let _ = timeout(SHUTDOWN_TIMEOUT, link_tx.shutdown()).await;
                return Ok::<(), anyhow::Error>(());
            }
            match timeout(RADIO_WRITE_TIMEOUT, async {
                link_tx.write_all(&buf[..n]).await?;
                link_tx.flush().await
            })
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(err)) => return Err(err).context("write to radio link"),
                Err(_) => bail!("radio write timed out"),
            }
        }
    };

    let outcome = tokio::select! {
        res = radio_to_node => res,
        res = node_to_radio => res,
    };
    if let Err(error) = outcome {
        events(
            "link_error",
            serde_json::json!({ "slot": config.slot, "error": format!("{error:#}") }),
        );
    }
    events("link_down", serde_json::json!({ "slot": config.slot }));
    Ok(())
}

/// Callback-backed link for either legacy loopback or raw-pipe `--adapter-socket`
/// mode. Bytes received from the radio go into the returned sender; bytes for
/// the radio are passed to `outbound`, which acknowledges each chunk after the
/// radio drains it. When the bridge ends normally, up to 500 ms is allowed for
/// trailing outbound bytes (e.g. a `CLOSE` record) to drain before `closed` runs.
pub fn spawn_callback_target(
    runtime: &tokio::runtime::Handle,
    target: LinkTarget,
    events: Events,
    outbound: impl Fn(Vec<u8>, oneshot::Sender<()>) + Send + 'static,
    closed: impl FnOnce() + Send + 'static,
) -> mpsc::Sender<Vec<u8>> {
    let (bridge_end, pump_end) = tokio::io::duplex(64 * 1024);
    let (inbound_tx, mut inbound_rx) = mpsc::channel::<Vec<u8>>(32);
    let (outbound_ended, ended) = oneshot::channel();
    let (mut pump_read, mut pump_write) = tokio::io::split(pump_end);
    runtime.spawn(async move {
        // Radio -> bridge. When the radio side drops the sender, shut the
        // write half so the bridge reads end-of-stream and returns.
        let inbound = tokio::spawn(async move {
            while let Some(bytes) = inbound_rx.recv().await {
                if bytes.len() > RAW_PIPE_CHUNK_BYTES {
                    break;
                }
                if pump_write.write_all(&bytes).await.is_err() {
                    break;
                }
            }
            let _ = pump_write.shutdown().await;
        });
        // Bridge -> radio.
        let mut outbound = tokio::spawn(async move {
            let mut buffer = vec![0_u8; RAW_PIPE_CHUNK_BYTES];
            while let Ok(n) = pump_read.read(&mut buffer).await {
                if n == 0 {
                    break;
                }
                let (done, wait) = oneshot::channel();
                outbound(buffer[..n].to_vec(), done);
                if !matches!(timeout(RADIO_WRITE_TIMEOUT, wait).await, Ok(Ok(()))) {
                    break;
                }
            }
            let _ = outbound_ended.send(());
        });
        let mut ended_from_radio = false;
        tokio::select! {
            result = run_target(bridge_end, target, events.clone()) => {
                if let Err(error) = result {
                    events("bridge_failed", serde_json::json!({ "error": format!("{error:#}") }));
                }
            }
            _ = ended => {
                ended_from_radio = true;
                events("link_error", serde_json::json!({"error":"radio callback ended or timed out"}));
            }
        }
        inbound.abort();
        let _ = inbound.await;
        if ended_from_radio || timeout(SHUTDOWN_TIMEOUT, &mut outbound).await.is_err() {
            outbound.abort();
            let _ = outbound.await;
        }
        closed();
    });
    inbound_tx
}

/// Legacy callback-backed frame bridge helper preserved for existing callers.
pub fn spawn_callback_link(
    runtime: &tokio::runtime::Handle,
    local: SocketAddr,
    node: SocketAddr,
    events: Events,
    outbound: impl Fn(Vec<u8>, oneshot::Sender<()>) + Send + 'static,
    closed: impl FnOnce() + Send + 'static,
) -> mpsc::Sender<Vec<u8>> {
    spawn_callback_target(
        runtime,
        LinkTarget::Legacy { local, node },
        events,
        outbound,
        closed,
    )
}

/// Parse and sanity-check a loopback address for the adapter's local side.
pub fn loopback(address: SocketAddr) -> Result<SocketAddr> {
    if !address.ip().is_loopback() {
        bail!("{address} must be a loopback address so frames cannot leave by another network");
    }
    Ok(address)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::TempSocketDir;
    use std::sync::Mutex as StdMutex;

    #[tokio::test]
    async fn link_loss_closes_an_incomplete_local_frame_without_waiting_for_timeout() {
        let node = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = free_port().await;
        let (link, peer) = tokio::io::duplex(1024);
        let (events, log) = quiet();
        let bridge = tokio::spawn(run(link, local, node.local_addr().unwrap(), events));
        wait_until(|| log.lock().unwrap().iter().any(|e| e == "link_up")).await;
        let mut stalled = TcpStream::connect(local).await.unwrap();
        stalled.write_all(&[0]).await.unwrap();
        // Ensure the connection was accepted before causing the radio loss.
        tokio::task::yield_now().await;
        drop(peer);
        bridge.await.unwrap().unwrap();
        let mut byte = [0u8; 1];
        let result = timeout(Duration::from_millis(500), stalled.read(&mut byte)).await;
        assert!(
            matches!(result, Ok(Ok(0)) | Ok(Err(_))),
            "stalled local socket survived link shutdown"
        );
    }

    #[tokio::test]
    async fn cancelling_the_bridge_drops_its_radio_reader() {
        let node = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = free_port().await;
        let (link, mut peer) = tokio::io::duplex(1024);
        let (events, log) = quiet();
        let bridge = tokio::spawn(run(link, local, node.local_addr().unwrap(), events));
        wait_until(|| log.lock().unwrap().iter().any(|e| e == "link_up")).await;
        bridge.abort();
        assert!(bridge.await.unwrap_err().is_cancelled());
        let mut byte = [0u8; 1];
        assert_eq!(
            timeout(Duration::from_millis(500), peer.read(&mut byte))
                .await
                .expect("radio reader leaked")
                .unwrap(),
            0
        );
        assert!(TcpStream::connect(local).await.is_err());
    }

    #[tokio::test]
    async fn a_stalled_radio_callback_times_out_and_closes_the_route() {
        let node = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = free_port().await;
        let (events, log) = quiet();
        let (write_tx, mut write_rx) = mpsc::unbounded_channel();
        let (closed_tx, closed_rx) = oneshot::channel();
        let radio = spawn_callback_link(
            &tokio::runtime::Handle::current(),
            local,
            node.local_addr().unwrap(),
            events,
            move |bytes, done| {
                let _ = write_tx.send((bytes, done));
            },
            move || {
                let _ = closed_tx.send(());
            },
        );
        wait_until(|| log.lock().unwrap().iter().any(|e| e == "link_up")).await;
        let mut sender = TcpStream::connect(local).await.unwrap();
        write_frame(&mut sender, b"blocked on radio").await.unwrap();
        let (_bytes, held_acknowledgement) = write_rx.recv().await.unwrap();
        // Advance only after the callback is waiting, avoiding real socket I/O
        // under the fake clock. No ten-second wall-clock sleep is needed.
        tokio::time::pause();
        tokio::time::advance(IO_TIMEOUT * 5).await;
        closed_rx.await.unwrap();
        tokio::time::resume();
        assert!(TcpStream::connect(local).await.is_err());
        assert!(radio.is_closed());
        drop(held_acknowledgement);
    }

    #[tokio::test]
    async fn losing_one_link_keeps_the_other_next_hop_working() {
        let node = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first = free_port().await;
        let second = free_port().await;
        assert_ne!(first, second);
        let (one, peer_one) = tokio::io::duplex(1024);
        let (two, mut peer_two) = tokio::io::duplex(1024);
        let (events_one, log_one) = quiet();
        let (events_two, log_two) = quiet();
        let job_one = tokio::spawn(run(one, first, node.local_addr().unwrap(), events_one));
        let job_two = tokio::spawn(run(two, second, node.local_addr().unwrap(), events_two));
        wait_until(|| {
            log_one.lock().unwrap().iter().any(|e| e == "link_up")
                && log_two.lock().unwrap().iter().any(|e| e == "link_up")
        })
        .await;
        drop(peer_one);
        job_one.await.unwrap().unwrap();
        let mut sender = TcpStream::connect(second).await.unwrap();
        write_frame(&mut sender, b"still connected").await.unwrap();
        assert_eq!(
            read_frame(&mut peer_two).await.unwrap().unwrap(),
            b"still connected"
        );
        write_frame(&mut peer_two, b"return path").await.unwrap();
        let (mut delivered, _) = node.accept().await.unwrap();
        assert_eq!(
            read_frame(&mut delivered).await.unwrap().unwrap(),
            b"return path"
        );
        drop(peer_two);
        job_two.await.unwrap().unwrap();
    }

    fn quiet() -> (Events, Arc<StdMutex<Vec<String>>>) {
        let log = Arc::new(StdMutex::new(Vec::new()));
        let sink = log.clone();
        (
            Arc::new(move |event: &str, _| sink.lock().unwrap().push(event.to_string())),
            log,
        )
    }

    // Same rule as pathweft-node's test ports (separate crate, no shared helper):
    // a port below the ephemeral range, scanned from a pseudo-random start, so
    // another test's outgoing connection cannot take it between the probe here
    // and the bind by the bridge. Recently handed-out ports are not repeated.
    async fn free_port() -> SocketAddr {
        use std::collections::HashSet;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::{LazyLock, Mutex as StdMutex2};
        use std::time::{SystemTime, UNIX_EPOCH};
        static GIVEN: LazyLock<StdMutex2<HashSet<u16>>> =
            LazyLock::new(|| StdMutex2::new(HashSet::new()));
        static CALLS: AtomicU64 = AtomicU64::new(0);
        const FIRST: u16 = 12000;
        const LAST: u16 = 30000;
        let mut given = GIVEN.lock().unwrap();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        let seed =
            nanos ^ u64::from(std::process::id()) << 32 ^ CALLS.fetch_add(1, Ordering::Relaxed);
        let len = u64::from(LAST - FIRST + 1);
        let start = (seed % len) as u16;
        for step in 0..LAST - FIRST + 1 {
            let port = FIRST + (start + step) % (LAST - FIRST + 1);
            if given.contains(&port) {
                continue;
            }
            if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
                if given.len() >= 256 {
                    given.clear();
                }
                given.insert(port);
                return SocketAddr::from(([127, 0, 0, 1], port));
            }
        }
        panic!("no free loopback port in {FIRST}..={LAST}");
    }

    async fn wait_until(mut check: impl FnMut() -> bool) {
        for _ in 0..200 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("condition not reached");
    }

    #[tokio::test]
    async fn frames_cross_in_both_directions_and_port_closes_with_the_link() {
        let node = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = free_port().await;
        let (link, mut peer) = tokio::io::duplex(64 * 1024);
        let (events, log) = quiet();
        let bridge = tokio::spawn(run(link, local, node.local_addr().unwrap(), events));
        wait_until(|| log.lock().unwrap().iter().any(|e| e == "link_up")).await;

        // Outbound: the node sends a full-size frame to the local port; it appears on the link.
        let big = vec![b'x'; MAX_FRAME_BYTES];
        let mut sender = TcpStream::connect(local).await.unwrap();
        write_frame(&mut sender, &big).await.unwrap();
        assert_eq!(read_frame(&mut peer).await.unwrap().unwrap(), big);

        // Inbound: a frame from the link is delivered to the node's listener.
        write_frame(&mut peer, b"{\"hello\":1}").await.unwrap();
        let (mut delivered, _) = node.accept().await.unwrap();
        assert_eq!(
            read_frame(&mut delivered).await.unwrap().unwrap(),
            b"{\"hello\":1}"
        );

        // Link loss: the bridge ends and the local port refuses new sends.
        drop(peer);
        bridge.await.unwrap().unwrap();
        assert!(TcpStream::connect(local).await.is_err());
        assert!(log.lock().unwrap().iter().any(|e| e == "link_down"));
    }

    #[tokio::test]
    async fn oversized_link_frame_drops_the_link() {
        let node = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = free_port().await;
        let (link, mut peer) = tokio::io::duplex(1024);
        let (events, log) = quiet();
        let bridge = tokio::spawn(run(link, local, node.local_addr().unwrap(), events));
        peer.write_all(&(MAX_FRAME_BYTES as u32 + 1).to_be_bytes())
            .await
            .unwrap();
        bridge.await.unwrap().unwrap();
        assert!(log.lock().unwrap().iter().any(|e| e == "link_error"));
    }

    #[tokio::test]
    async fn oversized_local_frame_is_rejected_without_touching_the_link() {
        let node = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = free_port().await;
        let (link, mut peer) = tokio::io::duplex(1024);
        let (events, log) = quiet();
        let _bridge = tokio::spawn(run(link, local, node.local_addr().unwrap(), events));
        wait_until(|| log.lock().unwrap().iter().any(|e| e == "link_up")).await;
        let mut sender = TcpStream::connect(local).await.unwrap();
        sender.write_all(&0_u32.to_be_bytes()).await.unwrap();
        wait_until(|| log.lock().unwrap().iter().any(|e| e == "outbound_rejected")).await;
        let mut byte = [0_u8; 1];
        assert!(
            timeout(Duration::from_millis(200), peer.read(&mut byte))
                .await
                .is_err(),
            "nothing reached the link"
        );
    }

    #[tokio::test]
    async fn dropping_a_callback_link_closes_the_local_port() {
        let node = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = free_port().await;
        let (events, log) = quiet();
        let (sent_tx, mut sent_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (closed_tx, closed_rx) = tokio::sync::oneshot::channel::<()>();
        let radio = spawn_callback_link(
            &tokio::runtime::Handle::current(),
            local,
            node.local_addr().unwrap(),
            events,
            move |bytes, done| {
                let _ = sent_tx.send(bytes);
                let _ = done.send(());
            },
            move || {
                let _ = closed_tx.send(());
            },
        );
        wait_until(|| log.lock().unwrap().iter().any(|e| e == "link_up")).await;

        // Node -> radio.
        let mut sender = TcpStream::connect(local).await.unwrap();
        write_frame(&mut sender, b"out").await.unwrap();
        let mut seen = Vec::new();
        while seen.len() < 7 {
            seen.extend(sent_rx.recv().await.unwrap());
        }
        assert_eq!(&seen[4..], b"out");

        // Radio -> node, delivered in arbitrary chunks.
        radio.try_send(vec![0, 0, 0]).unwrap();
        radio.try_send(vec![2, b'i', b'n']).unwrap();
        let (mut delivered, _) = node.accept().await.unwrap();
        assert_eq!(read_frame(&mut delivered).await.unwrap().unwrap(), b"in");

        // The radio link drops: the port must close promptly.
        drop(radio);
        timeout(Duration::from_secs(2), closed_rx)
            .await
            .expect("link closed")
            .unwrap();
        assert!(TcpStream::connect(local).await.is_err());
    }

    #[test]
    fn local_side_must_be_loopback() {
        assert!(loopback("127.0.0.1:9000".parse().unwrap()).is_ok());
        assert!(loopback("192.168.0.10:9000".parse().unwrap()).is_err());
    }

    type EventLog = Arc<StdMutex<Vec<(String, serde_json::Value)>>>;

    fn event_log() -> (Events, EventLog) {
        let log = Arc::new(StdMutex::new(Vec::new()));
        let sink = log.clone();
        (
            Arc::new(move |event: &str, details| {
                sink.lock().unwrap().push((event.to_string(), details));
            }),
            log,
        )
    }

    async fn read_attach_header(stream: &mut UnixStream) -> serde_json::Value {
        let mut len_buf = [0_u8; 4];
        stream.read_exact(&mut len_buf).await.unwrap();
        let len = u32::from_be_bytes(len_buf) as usize;
        assert!((1..=MAX_ATTACH_HEADER_BYTES).contains(&len));
        let mut body = vec![0_u8; len];
        stream.read_exact(&mut body).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    fn sample_peer_hex() -> String {
        format!("{}{}", "1".repeat(64), "a".repeat(64))
    }

    #[test]
    fn raw_pipe_attach_header_format_and_validation() {
        let anon = RawPipeConfig {
            socket: PathBuf::from("/tmp/adapter.sock"),
            role: AdapterRole::Initiator,
            slot: "ble-0".into(),
            expected_peer: None,
        };
        let header: serde_json::Value =
            serde_json::from_slice(&anon.attach_header_bytes().unwrap()).unwrap();
        let obj = header.as_object().unwrap();
        assert_eq!(obj.len(), 4);
        assert_eq!(obj["adapter"], 1);
        assert_eq!(obj["role"], "initiator");
        assert_eq!(obj["kind"], "ble");
        assert_eq!(obj["slot"], "ble-0");
        assert!(!obj.contains_key("expected_peer"));

        let peer = sample_peer_hex();
        let pinned = RawPipeConfig {
            socket: PathBuf::from("/tmp/adapter.sock"),
            role: AdapterRole::Responder,
            slot: "127.0.0.1:47101".into(),
            expected_peer: Some(peer.clone()),
        };
        let header: serde_json::Value =
            serde_json::from_slice(&pinned.attach_header_bytes().unwrap()).unwrap();
        let obj = header.as_object().unwrap();
        assert_eq!(obj.len(), 5);
        assert_eq!(obj["role"], "responder");
        assert_eq!(obj["slot"], "127.0.0.1:47101");
        assert_eq!(obj["expected_peer"], peer);

        // Reject invalid slots and socket paths.
        for bad in [
            RawPipeConfig {
                socket: PathBuf::new(),
                ..anon.clone()
            },
            RawPipeConfig {
                slot: "".into(),
                ..anon.clone()
            },
            RawPipeConfig {
                slot: "ble 0".into(),
                ..anon.clone()
            },
            RawPipeConfig {
                slot: "ble\n0".into(),
                ..anon.clone()
            },
            RawPipeConfig {
                slot: "é".into(),
                ..anon.clone()
            },
            RawPipeConfig {
                slot: "a".repeat(65),
                ..anon.clone()
            },
        ] {
            assert!(bad.attach_header_bytes().is_err(), "accepted {bad:?}");
        }

        // Reject invalid expected_peer strings.
        for bad_peer in [
            "abcd".into(),
            sample_peer_hex().to_uppercase(),
            format!("{}z", "a".repeat(127)),
            format!("{}{}", "0".repeat(64), "a".repeat(64)),
            format!("{}{}", "a".repeat(64), "0".repeat(64)),
        ] {
            let cfg = RawPipeConfig {
                expected_peer: Some(bad_peer),
                ..anon.clone()
            };
            assert!(cfg.attach_header_bytes().is_err());
        }

        // ServeTargets::RawPipe validation.
        assert!(
            ServeTargets::RawPipe {
                socket: PathBuf::from("/tmp/adapter.sock"),
                slots: vec!["ble-0".into(), "ble-1".into()],
                expected_peer: Some(peer),
            }
            .validate()
            .is_ok()
        );
        for bad_serve in [
            ServeTargets::RawPipe {
                socket: PathBuf::from("/tmp/adapter.sock"),
                slots: vec![],
                expected_peer: None,
            },
            ServeTargets::RawPipe {
                socket: PathBuf::from("/tmp/adapter.sock"),
                slots: vec!["ble-0".into(), "ble-0".into()],
                expected_peer: None,
            },
            ServeTargets::RawPipe {
                socket: PathBuf::from("/tmp/adapter.sock"),
                slots: vec!["a".into(), "b".into(), "c".into()],
                expected_peer: None,
            },
        ] {
            assert!(bad_serve.validate().is_err());
        }
    }

    #[tokio::test]
    async fn raw_pipe_streams_unframed_bytes_both_directions_and_closes_on_radio_drop() {
        let dir = TempSocketDir::new();
        let sock = dir.path("adapter.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let (link, mut peer) = tokio::io::duplex(128 * 1024);
        let (events, log) = event_log();
        let pipe = tokio::spawn(run_raw_pipe(
            link,
            RawPipeConfig {
                socket: sock.clone(),
                role: AdapterRole::Initiator,
                slot: "ble-0".into(),
                expected_peer: None,
            },
            events,
        ));

        let (mut unix, _) = listener.accept().await.unwrap();
        let hdr = read_attach_header(&mut unix).await;
        assert_eq!(hdr["adapter"], 1);
        assert_eq!(hdr["role"], "initiator");
        assert_eq!(hdr["kind"], "ble");
        assert_eq!(hdr["slot"], "ble-0");
        wait_until(|| log.lock().unwrap().iter().any(|(e, _)| e == "link_up")).await;

        // Send unframed binary data exceeding MAX_FRAME_BYTES (including leading 0x01) both ways.
        let mut out_payload = vec![0x01_u8, 0x00, 0xfe, 0xff];
        out_payload.extend(std::iter::repeat_n(0x42_u8, MAX_FRAME_BYTES + 8000));
        let out_expected = out_payload.clone();
        let write_peer = tokio::spawn(async move {
            peer.write_all(&out_payload).await.unwrap();
            peer.flush().await.unwrap();
            peer
        });
        let mut received = vec![0_u8; out_expected.len()];
        unix.read_exact(&mut received).await.unwrap();
        assert_eq!(received, out_expected);
        let mut peer = write_peer.await.unwrap();

        let mut in_payload = vec![0x01_u8, 0xde, 0xad, 0xbe, 0xef];
        in_payload.extend(std::iter::repeat_n(0x7a_u8, MAX_FRAME_BYTES + 4096));
        let in_expected = in_payload.clone();
        let write_unix = tokio::spawn(async move {
            unix.write_all(&in_payload).await.unwrap();
            unix.flush().await.unwrap();
            unix
        });
        let mut got_in = vec![0_u8; in_expected.len()];
        peer.read_exact(&mut got_in).await.unwrap();
        assert_eq!(got_in, in_expected);
        let mut unix = write_unix.await.unwrap();

        // Dropping radio peer closes Unix stream promptly and emits link_down.
        drop(peer);
        let mut tail = Vec::new();
        assert_eq!(
            timeout(Duration::from_secs(1), unix.read_to_end(&mut tail))
                .await
                .unwrap()
                .unwrap(),
            0
        );
        pipe.await.unwrap().unwrap();
        assert!(log.lock().unwrap().iter().any(|(e, _)| e == "link_down"));
    }

    #[tokio::test]
    async fn raw_pipe_node_close_tears_down_radio_promptly() {
        let dir = TempSocketDir::new();
        let sock = dir.path("adapter.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let (link, mut peer) = tokio::io::duplex(4096);
        let (events, log) = event_log();
        let pipe = tokio::spawn(run_raw_pipe(
            link,
            RawPipeConfig {
                socket: sock,
                role: AdapterRole::Responder,
                slot: "ble-0".into(),
                expected_peer: Some(sample_peer_hex()),
            },
            events,
        ));

        let (mut unix, _) = listener.accept().await.unwrap();
        let hdr = read_attach_header(&mut unix).await;
        assert_eq!(hdr["role"], "responder");
        assert_eq!(hdr["expected_peer"], sample_peer_hex());
        // Node rejects/drops the Unix stream.
        drop(unix);

        let mut byte = [0_u8; 1];
        let res = timeout(Duration::from_secs(1), peer.read(&mut byte))
            .await
            .expect("radio peer should close promptly");
        assert!(matches!(res, Ok(0) | Err(_)));
        pipe.await.unwrap().unwrap();
        assert!(log.lock().unwrap().iter().any(|(e, _)| e == "link_down"));
    }

    #[tokio::test]
    async fn raw_pipe_missing_socket_reports_link_error_without_crashing() {
        let dir = TempSocketDir::new();
        let missing = dir.path("missing.sock");
        let (link, _peer) = tokio::io::duplex(1024);
        let (events, log) = event_log();
        run_raw_pipe(
            link,
            RawPipeConfig {
                socket: missing,
                role: AdapterRole::Initiator,
                slot: "ble-0".into(),
                expected_peer: None,
            },
            events,
        )
        .await
        .unwrap();
        let entries = log.lock().unwrap();
        assert!(entries.iter().any(|(e, _)| e == "link_error"));
        assert!(entries.iter().any(|(e, _)| e == "link_down"));
    }

    #[tokio::test]
    async fn raw_pipe_stalled_radio_write_times_out_and_closes_unix_pipe() {
        let dir = TempSocketDir::new();
        let sock = dir.path("adapter.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        // Tiny 64B duplex pipe that fills immediately because `peer` never reads.
        let (link, peer) = tokio::io::duplex(64);
        let (events, log) = event_log();
        let pipe = tokio::spawn(run_raw_pipe(
            link,
            RawPipeConfig {
                socket: sock,
                role: AdapterRole::Initiator,
                slot: "ble-stall".into(),
                expected_peer: None,
            },
            events,
        ));

        let (mut unix, _) = listener.accept().await.unwrap();
        let _hdr = read_attach_header(&mut unix).await;
        unix.write_all(&[0x55_u8; 4096]).await.unwrap();
        unix.flush().await.unwrap();
        // Let real task drain Unix socket buffer and block on `link_tx.write_all`.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!pipe.is_finished());

        tokio::time::pause();
        tokio::time::advance(RADIO_WRITE_TIMEOUT + Duration::from_millis(50)).await;
        tokio::time::resume();

        pipe.await.unwrap().unwrap();
        let mut b = [0_u8; 1];
        let unix_eof = timeout(Duration::from_secs(1), unix.read(&mut b)).await;
        assert!(matches!(unix_eof, Ok(Ok(0)) | Ok(Err(_))));
        drop(peer);

        let entries = log.lock().unwrap();
        assert!(entries.iter().any(|(e, _)| e == "link_error"));
        assert!(entries.iter().any(|(e, _)| e == "link_down"));
    }

    #[tokio::test]
    async fn raw_pipe_cancelling_drops_radio_and_unix_streams() {
        let dir = TempSocketDir::new();
        let sock = dir.path("adapter.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let (link, mut peer) = tokio::io::duplex(1024);
        let (events, log) = event_log();
        let pipe = tokio::spawn(run_raw_pipe(
            link,
            RawPipeConfig {
                socket: sock,
                role: AdapterRole::Initiator,
                slot: "ble-0".into(),
                expected_peer: None,
            },
            events,
        ));

        let (mut unix, _) = listener.accept().await.unwrap();
        let _ = read_attach_header(&mut unix).await;
        wait_until(|| log.lock().unwrap().iter().any(|(e, _)| e == "link_up")).await;

        pipe.abort();
        assert!(pipe.await.unwrap_err().is_cancelled());

        let mut b = [0_u8; 1];
        assert!(matches!(
            timeout(Duration::from_secs(1), peer.read(&mut b)).await,
            Ok(Ok(0)) | Ok(Err(_))
        ));
        assert!(matches!(
            timeout(Duration::from_secs(1), unix.read(&mut b)).await,
            Ok(Ok(0)) | Ok(Err(_))
        ));
    }

    #[tokio::test]
    async fn raw_pipe_callback_link_streams_drains_close_and_enforces_stall_timeout() {
        let dir = TempSocketDir::new();
        let sock = dir.path("adapter.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();

        // Part A: normal streaming + draining trailing bytes before closing.
        let (events, log) = event_log();
        let (sent_tx, mut sent_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (closed_tx, closed_rx) = oneshot::channel::<()>();
        let radio = spawn_callback_target(
            &tokio::runtime::Handle::current(),
            LinkTarget::RawPipe(RawPipeConfig {
                socket: sock.clone(),
                role: AdapterRole::Initiator,
                slot: "ble-cb".into(),
                expected_peer: None,
            }),
            events,
            move |bytes, done| {
                let _ = sent_tx.send(bytes);
                let _ = done.send(());
            },
            move || {
                let _ = closed_tx.send(());
            },
        );
        let (mut unix, _) = listener.accept().await.unwrap();
        let hdr = read_attach_header(&mut unix).await;
        assert_eq!(hdr["slot"], "ble-cb");
        wait_until(|| log.lock().unwrap().iter().any(|(e, _)| e == "link_up")).await;

        radio.try_send(vec![0x01, 0xaa]).unwrap();
        radio.try_send(vec![0xbb, 0xcc]).unwrap();
        let mut from_radio = [0_u8; 4];
        unix.read_exact(&mut from_radio).await.unwrap();
        assert_eq!(from_radio, [0x01, 0xaa, 0xbb, 0xcc]);

        unix.write_all(b"CLOSE-RECORD-17B!").await.unwrap();
        unix.shutdown().await.unwrap();
        drop(unix);

        timeout(Duration::from_secs(2), closed_rx)
            .await
            .expect("callback closed")
            .unwrap();
        let mut drained = Vec::new();
        while let Ok(chunk) = sent_rx.try_recv() {
            drained.extend(chunk);
        }
        assert_eq!(drained, b"CLOSE-RECORD-17B!");
        drop(radio);

        // Part B: stalled outbound radio callback hits 10s watchdog and closes Unix pipe.
        let (events2, log2) = event_log();
        let (write_tx, mut write_rx) = mpsc::unbounded_channel();
        let (closed_tx2, closed_rx2) = oneshot::channel::<()>();
        let radio2 = spawn_callback_target(
            &tokio::runtime::Handle::current(),
            LinkTarget::RawPipe(RawPipeConfig {
                socket: sock,
                role: AdapterRole::Responder,
                slot: "ble-cb-stall".into(),
                expected_peer: None,
            }),
            events2,
            move |bytes, done| {
                let _ = write_tx.send((bytes, done));
            },
            move || {
                let _ = closed_tx2.send(());
            },
        );
        let (mut unix2, _) = listener.accept().await.unwrap();
        let _ = read_attach_header(&mut unix2).await;
        wait_until(|| log2.lock().unwrap().iter().any(|(e, _)| e == "link_up")).await;

        unix2.write_all(b"stalled").await.unwrap();
        let (_bytes, held_done) = write_rx.recv().await.unwrap();
        tokio::time::pause();
        tokio::time::advance(RADIO_WRITE_TIMEOUT).await;
        closed_rx2.await.unwrap();
        tokio::time::resume();

        let mut b = [0_u8; 1];
        assert!(matches!(
            timeout(Duration::from_secs(1), unix2.read(&mut b)).await,
            Ok(Ok(0)) | Ok(Err(_))
        ));
        assert!(radio2.is_closed());
        drop(held_done);
    }

    #[tokio::test]
    async fn raw_pipe_losing_one_slot_keeps_other_slot_working() {
        let dir = TempSocketDir::new();
        let sock = dir.path("adapter.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let targets = ServeTargets::RawPipe {
            socket: sock,
            slots: vec!["ble-0".into(), "ble-1".into()],
            expected_peer: None,
        };
        let (one, peer_one) = tokio::io::duplex(4096);
        let (two, mut peer_two) = tokio::io::duplex(4096);
        let (events_one, log_one) = event_log();
        let (events_two, log_two) = event_log();

        let job_one = tokio::spawn(run_target(one, targets.target_for(0), events_one));
        let (mut unix_one, _) = listener.accept().await.unwrap();
        assert_eq!(read_attach_header(&mut unix_one).await["slot"], "ble-0");

        let job_two = tokio::spawn(run_target(two, targets.target_for(1), events_two));
        let (mut unix_two, _) = listener.accept().await.unwrap();
        assert_eq!(read_attach_header(&mut unix_two).await["slot"], "ble-1");

        wait_until(|| {
            log_one.lock().unwrap().iter().any(|(e, _)| e == "link_up")
                && log_two.lock().unwrap().iter().any(|(e, _)| e == "link_up")
        })
        .await;

        drop(peer_one);
        job_one.await.unwrap().unwrap();

        peer_two.write_all(b"still connected").await.unwrap();
        let mut buf = [0_u8; 15];
        unix_two.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"still connected");

        unix_two.write_all(b"return path").await.unwrap();
        let mut ret = [0_u8; 11];
        peer_two.read_exact(&mut ret).await.unwrap();
        assert_eq!(&ret, b"return path");

        drop(peer_two);
        job_two.await.unwrap().unwrap();
    }
}
