use anyhow::{Result, bail, ensure};
use std::net::{IpAddr, SocketAddr};

#[derive(Clone)]
pub struct LocalRelayException {
    pub host: String,
    pub ip: IpAddr,
    pub port: u16,
    pub network_id: String,
}
impl LocalRelayException {
    fn matches(&self, r: &ApprovedRelay, ip: IpAddr) -> bool {
        self.host == r.host
            && self.port == r.port
            && self.ip == ip
            && !self.network_id.is_empty()
            && self.network_id == r.network
            && match ip {
                IpAddr::V4(v) => v.is_private(),
                IpAddr::V6(v) => v.is_unique_local(),
            }
    }
}

// Intentionally no Debug: even paths may identify an owner.
#[derive(Clone)]
pub struct ApprovedRelay {
    pub(super) url: String,
    pub(super) host: String,
    port: u16,
    pub(super) network: String,
    local: Option<LocalRelayException>,
    #[cfg(any(test, feature = "test-support"))]
    lab: bool,
}
impl ApprovedRelay {
    pub fn new(
        url: &str,
        approved: &[String],
        network: String,
        local: Option<LocalRelayException>,
    ) -> Result<Self> {
        ensure!(approved.iter().any(|a| a == url), "unapproved");
        ensure!(url.len() <= 255, "length");
        let Some((authority, path)) = url.strip_prefix("wss://").and_then(|s| s.split_once('/'))
        else {
            bail!("scheme or path")
        };
        ensure!(
            path.is_empty()
                || path.split('/').all(|p| !matches!(p, "" | "." | "..")
                    && p.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))),
            "path"
        );
        let (host, suffix) = if let Some(v) = authority.strip_prefix('[') {
            let Some((ip, tail)) = v.split_once(']') else {
                bail!("host")
            };
            ensure!(ip.parse::<std::net::Ipv6Addr>().is_ok(), "IPv6");
            (ip, tail)
        } else {
            authority.split_at(authority.find(':').unwrap_or(authority.len()))
        };
        let port = if suffix.is_empty() {
            443
        } else {
            let Some(p) = suffix.strip_prefix(':').and_then(|p| p.parse::<u16>().ok()) else {
                bail!("port")
            };
            ensure!(p != 0 && p != 443 && suffix == format!(":{p}"), "port");
            p
        };
        let r = Self {
            url: url.into(),
            host: host.into(),
            port,
            network,
            local,
            #[cfg(any(test, feature = "test-support"))]
            lab: false,
        };
        if let Ok(ip) = host.parse::<IpAddr>() {
            ensure!(ip.to_string() == host, "literal");
            r.validate(&[ip])?;
        } else {
            ensure!(
                host.contains('.')
                    && host.split('.').all(|l| (1..=63).contains(&l.len())
                        && !l.starts_with('-')
                        && !l.ends_with('-')
                        && l.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')),
                "DNS"
            );
            let tld = host.rsplit('.').next().unwrap_or_default();
            ensure!(
                tld.bytes().any(|b| b.is_ascii_lowercase())
                    && !tld.starts_with("0x")
                    && !matches!(
                        tld,
                        "localhost" | "internal" | "home" | "lan" | "onion" | "invalid" | "arpa"
                    )
                    && host != "localhost.localdomain"
                    && (tld != "local" || r.local.as_ref().is_some_and(|l| l.matches(&r, l.ip))),
                "local name"
            );
        }
        Ok(r)
    }
    pub fn host(&self) -> &str {
        &self.host
    }
    /// Test only: the approved URL, as a connection reports it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn approved_url(&self) -> &str {
        &self.url
    }
    pub fn validate(&self, ips: &[IpAddr]) -> Result<SocketAddr> {
        #[cfg(any(test, feature = "test-support"))]
        if self.lab {
            return Ok(SocketAddr::new(IpAddr::from([127, 0, 0, 1]), self.port));
        }
        ensure!(
            !ips.is_empty()
                && (ips.iter().all(global)
                    || ips
                        .iter()
                        .all(|&ip| self.local.as_ref().is_some_and(|l| l.matches(self, ip)))),
            "address policy"
        );
        Ok(SocketAddr::new(ips[0], self.port))
    }
    pub(super) async fn resolve(&self) -> Result<SocketAddr> {
        if let Ok(ip) = self.host.parse() {
            return self.validate(&[ip]);
        }
        let ips = tokio::net::lookup_host((format!("{}.", self.host).as_str(), self.port))
            .await
            .map_err(|_| anyhow::anyhow!("DNS"))?
            .map(|a| a.ip())
            .collect::<Vec<_>>();
        self.validate(&ips)
    }
    /// Test relay with a canonical public name (usable in signed invites and
    /// descriptors) that connects to a loopback mock without DNS or TLS.
    #[cfg(any(test, feature = "test-support"))]
    pub fn lab_on(url: &str, port: u16, network: String) -> Self {
        Self {
            network,
            ..Self::lab_named(url, port)
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn lab_named(url: &str, port: u16) -> Self {
        Self {
            url: url.into(),
            ..Self::lab(port)
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn lab_connection(mut self) -> Self {
        self.url = self.handshake_url();
        self
    }
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn handshake_url(&self) -> String {
        if self.lab {
            format!("ws://127.0.0.1:{}/", self.port)
        } else {
            self.url.clone()
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn lab(port: u16) -> Self {
        Self {
            url: format!("ws://127.0.0.1:{port}/"),
            host: "127.0.0.1".into(),
            port,
            network: "lab".into(),
            local: None,
            lab: true,
        }
    }
}
/// Resolve a fixed host under the same public-address rule as relays.
pub(super) async fn resolve_global(host: &str, port: u16) -> Result<SocketAddr> {
    let ips = tokio::net::lookup_host((format!("{host}.").as_str(), port))
        .await
        .map_err(|_| anyhow::anyhow!("DNS"))?
        .map(|a| a.ip())
        .collect::<Vec<_>>();
    ensure!(!ips.is_empty() && ips.iter().all(global), "address policy");
    Ok(SocketAddr::new(ips[0], port))
}
pub(super) fn global(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            !v.is_private()
                && !v.is_loopback()
                && !v.is_link_local()
                && !v.is_documentation()
                && !matches!(v.octets(), [100, 64..=127, ..] | [198, 18..=19, ..])
                && !matches!(
                    v.octets(),
                    [0 | 224..=255, ..] | [192, 0, 0, _] | [192, 88, 99, _] | [168, 63, 129, 16]
                )
        }
        IpAddr::V6(v) => {
            let [a, b, ..] = v.segments();
            (0x2000..=0x3fff).contains(&a)
                && !matches!(
                    (a, b),
                    (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _) | (0x3fff, 0..=0xfff)
                )
        }
    }
}
