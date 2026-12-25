//! Step 3 (section 6.3): a local iroh relay for virtual phones, on
//! 127.0.0.1 only, with its own certificate for the emulator alias
//! (10.0.2.2), 127.0.0.1 and localhost. Prints one JSON line — the
//! payload of the `direct_test_relay` operation — then serves until
//! killed. The driver (step 3, part B) hands that line to the phone.

use iroh_relay::server::{
    CertConfig, QuicConfig, RelayConfig as RelayServerConfig, RelayUrls, Server, ServerConfig,
    TlsConfig,
};
use std::io::Write;
use std::net::Ipv4Addr;
use std::time::Duration;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    // One self-signed certificate for all three names the phone may use.
    let cert = rcgen::generate_simple_self_signed(vec![
        "10.0.2.2".to_string(),
        "127.0.0.1".to_string(),
        "localhost".to_string(),
    ])
    .expect("valid names");
    let cert_der = cert.cert.der().to_vec();
    let key = rustls::pki_types::PrivateKeyDer::from(rustls::pki_types::PrivatePkcs8KeyDer::from(
        cert.signing_key.serialize_der(),
    ));
    // The ring provider without post-quantum key exchange is enough for a
    // local test relay; iroh's own clients accept it.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let server_config = rustls::ServerConfig::builder_with_provider(provider.into())
        .with_safe_default_protocol_versions()
        .expect("protocols supported by the ring provider")
        .with_no_client_auth()
        .with_single_cert(vec![cert.cert.der().clone()], key)
        .expect("valid cert and key");

    // Pre-bind the HTTPS listener to learn its port for relay_urls (required
    // by protocol v3, as in iroh's test relay).
    let https_listener =
        std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind HTTPS listener");
    let https_port = https_listener.local_addr().expect("local address").port();
    let tls = TlsConfig::from_https_listener(https_listener, CertConfig::Manual { server_config })
        .expect("local address");

    // All three forms, because protocol v3 checks the URL the client used.
    let urls = RelayUrls::new([
        format!("https://10.0.2.2:{https_port}")
            .parse()
            .expect("valid URL"),
        format!("https://127.0.0.1:{https_port}")
            .parse()
            .expect("valid URL"),
        format!("https://localhost:{https_port}")
            .parse()
            .expect("valid URL"),
    ])
    .expect("supported URLs");

    let mut relay = RelayServerConfig::new((Ipv4Addr::LOCALHOST, 0));
    relay.tls = Some(tls);
    relay.key_cache_capacity = Some(1024);
    // Access defaults to AllowAll in RelayConfig::new.
    relay.relay_urls = Some(urls);

    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    config.quic = Some(QuicConfig::new((Ipv4Addr::LOCALHOST, 0)));

    let server: Server = Server::spawn(config).await.expect("relay spawn");
    let quic_port = server.quic_addr().expect("configured").port();
    let cert_hex: String = cert_der.iter().map(|b| format!("{b:02x}")).collect();
    println!(
        "{{\"url\":\"https://10.0.2.2:{https_port}\",\"quic_port\":{quic_port},\"cert\":\"{cert_hex}\"}}"
    );
    let _ = std::io::stdout().flush();
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}
