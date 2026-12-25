//! Tests only; see tests/. The `serve_relay` entry point exists so R8b
//! can run its relay in a child process it can kill mid-run (dropping
//! the in-process server only drains gracefully).

use iroh::RelayUrl;
use iroh::test_utils::run_relay_server;

pub struct RelayHello {
    pub url: RelayUrl,
    pub quic_port: u16,
}

pub async fn start_relay() -> RelayHello {
    let (map, url, server) = run_relay_server().await.expect("relay server");
    let quic_port = map
        .get(&url)
        .and_then(|c| c.quic.as_ref().map(|q| q.port))
        .unwrap_or(0);
    // The server handle is `pub(crate)` in iroh; leak it so the relay
    // lives until this process is killed (the only intended end).
    Box::leak(Box::new(server));
    RelayHello { url, quic_port }
}
