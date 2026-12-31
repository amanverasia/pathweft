//! Canonical signed records. Check pins and local consent separately before activation.
use super::{Invalid, Reader, Result, carrier, keys::Secret, require};
use crate::{Envelope, Identity, NodeId, PublicKey, crypto};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use k256::schnorr::VerifyingKey;
use sha2::{Digest, Sha256};
use std::net::{Ipv4Addr, Ipv6Addr};
use zeroize::Zeroizing;

const DESCRIPTOR: &[u8] = b"pathweft/internet/descriptor/v1";
const INVITE: &[u8] = b"pathweft/internet/invite/v1";
const D_PREFIX: &str = "pathweft:internet-descriptor/1/";

// Syntax and literal addresses only. DNS, rebinding and network policy belong to the connector.
pub fn canonical_relay(url: &str) -> bool {
    if url.len() > 255 || !url.is_ascii() {
        return false;
    }
    let Some((authority, path)) = url.strip_prefix("wss://").and_then(|s| s.split_once('/')) else {
        return false;
    };
    if !path.is_empty()
        && path.split('/').any(|s| {
            matches!(s, "" | "." | "..")
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
        })
    {
        return false;
    }
    let host = if authority.ends_with(']') {
        authority
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let Ok(port) = p.parse::<u16>() else {
            return false;
        };
        if matches!(port, 0 | 443) || port.to_string() != p {
            return false;
        }
        h
    } else {
        authority
    };
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return ip.to_string() == host
            && !ip.is_private()
            && !ip.is_loopback()
            && !ip.is_link_local()
            && !ip.is_documentation()
            && !matches!(
                ip.octets(),
                [0 | 224..=255, ..]
                    | [100, 64..=127, ..]
                    | [192, 0, 0, 0..=8 | 11..=255]
                    | [192, 88, 99, _]
                    | [198, 18 | 19, ..]
            );
    }
    if let Some(literal) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        let Ok(ip) = literal.parse::<Ipv6Addr>() else {
            return false;
        };
        return ip.to_string() == literal
            && matches!(ip.segments()[0], 0x2000..=0x3fff)
            && !matches!(
                ip.segments(),
                [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..]
            );
    }
    let Some((_, last)) = host.rsplit_once('.') else {
        return false;
    };
    !matches!(
        last,
        "localhost"
            | "local"
            | "internal"
            | "lan"
            | "home"
            | "onion"
            | "invalid"
            | "test"
            | "example"
    ) && host != "home.arpa"
        && !host.ends_with(".home.arpa")
        && !host.ends_with(".localdomain")
        && !last.bytes().all(|b| b.is_ascii_digit())
        && !last
            .strip_prefix("0x")
            .is_some_and(|s| s.bytes().all(|b| b.is_ascii_hexdigit()))
        && host.split('.').all(|s| {
            (1..=63).contains(&s.len())
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

#[derive(PartialEq, Eq)]
pub struct TransportDescriptor {
    pub identity: PublicKey,
    pub target: NodeId,
    pub mode: u8,
    pub generation: u64,
    pub sequence: u64,
    pub receiving_key: [u8; 32],
    pub relays: Vec<String>,
    pub capabilities: u16,
    pub created: u64,
    pub expires: u64,
}
pub struct InternetInvite {
    pub identity: PublicKey,
    pub invite_id: [u8; 32],
    pub dedicated_inbox_key: [u8; 32],
    pub relays: Vec<String>,
    pub capabilities: u16,
    pub created: u64,
    pub expires: u64,
    pub secret: Option<Secret>,
}
fn validate(
    key: &[u8; 32],
    relays: &[String],
    caps: u16,
    created: u64,
    expires: u64,
    now: u64,
    lifetime: u64,
) -> Result<()> {
    require(
        matches!(caps, 1 | 3)
            && created <= now.saturating_add(900)
            && expires > now
            && expires > created
            && expires - created <= lifetime
            && (1..=5).contains(&relays.len())
            && relays.windows(2).all(|p| p[0] < p[1])
            && relays.iter().all(|s| canonical_relay(s))
            && VerifyingKey::from_bytes(key).is_ok(),
    )
}
fn put_relays(out: &mut Vec<u8>, relays: &[String]) {
    out.push(relays.len() as u8);
    for s in relays {
        out.extend((s.len() as u16).to_be_bytes());
        out.extend(s.as_bytes())
    }
}
fn read_relays(r: &mut Reader) -> Result<Vec<String>> {
    let count = r.byte()?;
    require((1..=5).contains(&count))?;
    (0..count)
        .map(|_| {
            let s = r.sized()?;
            require(s.len() <= 255)?;
            Ok(std::str::from_utf8(s).map_err(|_| Invalid)?.to_owned())
        })
        .collect()
}
fn verified<'a>(b: &'a [u8], domain: &[u8]) -> Result<(PublicKey, Reader<'a>)> {
    require((129..=1600).contains(&b.len()))?;
    let (body, sig) = b.split_at(b.len() - 64);
    let mut r = Reader(body);
    require(r.byte()? == 1)?;
    let identity = PublicKey::from_bytes(&r.array()?)?;
    require(identity.verify(domain, body, sig.try_into().map_err(|_| Invalid)?))?;
    Ok((identity, r))
}
fn import(text: &str, prefix: &str) -> Result<Zeroizing<Vec<u8>>> {
    require(text.len() <= 4096)?;
    Ok(Zeroizing::new(
        URL_SAFE_NO_PAD
            .decode(text.strip_prefix(prefix).ok_or(Invalid)?)
            .map_err(|_| Invalid)?,
    ))
}
impl TransportDescriptor {
    fn check(&self, now: u64) -> Result<()> {
        require(matches!(self.mode, 1 | 2) && self.generation > 0 && self.sequence > 0)?;
        validate(
            &self.receiving_key,
            &self.relays,
            self.capabilities,
            self.created,
            self.expires,
            now,
            30 * 86400,
        )
    }
    pub fn sign(&self, id: &Identity, now: u64) -> Result<Vec<u8>> {
        self.check(now)?;
        require(id.public_key() == self.identity)?;
        let mut b = vec![1];
        b.extend(self.identity.to_bytes());
        b.extend(self.target.0);
        b.push(self.mode);
        b.extend(self.generation.to_be_bytes());
        b.extend(self.sequence.to_be_bytes());
        b.extend(self.receiving_key);
        put_relays(&mut b, &self.relays);
        b.extend(self.capabilities.to_be_bytes());
        b.extend(self.created.to_be_bytes());
        b.extend(self.expires.to_be_bytes());
        b.extend(id.sign(DESCRIPTOR, &b)?);
        Ok(b)
    }
    pub fn decode(b: &[u8], now: u64) -> Result<Self> {
        let (identity, mut r) = verified(b, DESCRIPTOR)?;
        let d = Self {
            identity,
            target: NodeId(r.array()?),
            mode: r.byte()?,
            generation: r.long()?,
            sequence: r.long()?,
            receiving_key: r.array()?,
            relays: read_relays(&mut r)?,
            capabilities: r.short()?,
            created: r.long()?,
            expires: r.long()?,
        };
        r.end()?;
        d.check(now)?;
        Ok(d)
    }
    pub fn export(&self, id: &Identity, now: u64) -> Result<String> {
        Ok(format!(
            "{D_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(self.sign(id, now)?)
        ))
    }
    pub fn import(text: &str, now: u64) -> Result<Self> {
        Self::decode(&import(text, D_PREFIX)?, now)
    }
    /// True for an advance, false for a retransmission. Reject conflicts and rollback.
    pub fn advances(&self, old: &Self) -> Result<bool> {
        require(self.identity == old.identity && self.target == old.target)?;
        if self == old {
            return Ok(false);
        }
        require(
            (self.generation, self.sequence) > (old.generation, old.sequence)
                && (self.generation != old.generation
                    || (self.mode == old.mode && self.receiving_key == old.receiving_key)),
        )?;
        Ok(true)
    }
}
impl InternetInvite {
    fn check(&self, now: u64) -> Result<()> {
        require(
            self.secret
                .as_ref()
                .is_some_and(|secret| secret.iter().any(|&byte| byte != 0)),
        )?;
        validate(
            &self.dedicated_inbox_key,
            &self.relays,
            self.capabilities,
            self.created,
            self.expires,
            now,
            86400,
        )
    }
    pub fn sign(&self, id: &Identity, now: u64) -> Result<Zeroizing<Vec<u8>>> {
        self.check(now)?;
        require(id.public_key() == self.identity)?;
        let mut b = Zeroizing::new(vec![1]);
        b.extend(self.identity.to_bytes());
        b.extend(self.invite_id);
        b.extend(self.dedicated_inbox_key);
        put_relays(&mut b, &self.relays);
        b.push(1);
        b.extend(self.capabilities.to_be_bytes());
        b.extend(self.created.to_be_bytes());
        b.extend(self.expires.to_be_bytes());
        b.reserve(97);
        b.push(self.secret.is_some() as u8);
        if let Some(secret) = &self.secret {
            b.extend_from_slice(&**secret)
        }
        let sig = id.sign(INVITE, &b)?;
        b.extend(sig);
        Ok(b)
    }
    pub fn decode(b: &[u8], now: u64) -> Result<Self> {
        let (identity, mut r) = verified(b, INVITE)?;
        let invite_id = r.array()?;
        let dedicated_inbox_key = r.array()?;
        let relays = read_relays(&mut r)?;
        require(r.byte()? == 1)?;
        let i = Self {
            identity,
            invite_id,
            dedicated_inbox_key,
            relays,
            capabilities: r.short()?,
            created: r.long()?,
            expires: r.long()?,
            secret: match r.byte()? {
                0 => None,
                1 => Some(Zeroizing::new(r.array()?)),
                _ => return Err(Invalid),
            },
        };
        r.end()?;
        i.check(now)?;
        Ok(i)
    }
    /// Export the new link form `https://pathweft.com/i#i=<base64url>` (no claimed name).
    pub fn export(&self, id: &Identity, now: u64) -> Result<Zeroizing<String>> {
        let mut text = Zeroizing::new(String::with_capacity(4096));
        text.push_str(crate::pair::INVITE_LINK_PREFIX);
        text.push_str("i=");
        URL_SAFE_NO_PAD.encode_string(&*self.sign(id, now)?, &mut text);
        Ok(text)
    }
    pub fn import(text: &str, now: u64) -> Result<Self> {
        let (body, _) = crate::pair::extract_invite_link_parts(text).ok_or(Invalid)?;
        let bytes = Zeroizing::new(URL_SAFE_NO_PAD.decode(body).map_err(|_| Invalid)?);
        Self::decode(&bytes, now)
    }
}

/// Unauthenticated application bytes. Verify the transcript or pinned endpoints before use.
pub enum Body {
    Data(Vec<u8>),
    Introduction(Vec<u8>),
    Approval(Vec<u8>),
    Update(Vec<u8>),
}
impl Body {
    pub fn parse(text: &str) -> Result<Self> {
        let (prefix, encoded) = text.split_once('.').ok_or(Invalid)?;
        let limit = match prefix {
            "pw1" => carrier::MAX_SIZE,
            "pwi1" | "pwa1" | "pwd1" => 2048,
            _ => return Err(Invalid),
        };
        require(encoded.len() <= 4 * limit.div_ceil(3))?;
        let bytes = STANDARD.decode(encoded).map_err(|_| Invalid)?;
        require(!bytes.is_empty() && bytes.len() <= limit)?;
        Ok(match prefix {
            "pw1" => Self::Data(bytes),
            "pwi1" => Self::Introduction(bytes),
            "pwa1" => Self::Approval(bytes),
            _ => Self::Update(bytes),
        })
    }
    pub fn encode(&self) -> String {
        let (p, b) = match self {
            Self::Data(b) => ("pw1", b),
            Self::Introduction(b) => ("pwi1", b),
            Self::Approval(b) => ("pwa1", b),
            Self::Update(b) => ("pwd1", b),
        };
        format!("{p}.{}", STANDARD.encode(b))
    }
    pub fn envelope(&self, sender: NodeId, local: NodeId) -> Result<Envelope> {
        let Self::Data(b) = self else {
            return Err(Invalid);
        };
        let e = carrier::decode_carrier(b)?;
        require(e.source == sender && e.destination == local)?;
        Ok(e)
    }
    pub fn update(&self, pin: PublicKey, local: NodeId, now: u64) -> Result<TransportDescriptor> {
        let Self::Update(b) = self else {
            return Err(Invalid);
        };
        let d = TransportDescriptor::decode(b, now)?;
        require(d.identity == pin && d.target == local)?;
        Ok(d)
    }
    pub fn introduction(invite: &[u8], descriptor: &[u8], now: u64) -> Result<Self> {
        let i = InternetInvite::decode(invite, now)?;
        let d = TransportDescriptor::decode(descriptor, now)?;
        require(d.target == i.identity.node_id())?;
        let mut b = transcript(i.invite_id, invite, descriptor)?;
        let tag = proof(&i, &b)?;
        b.extend_from_slice(&*tag);
        Ok(Self::Introduction(b))
    }
    pub fn verify_intro(
        &self,
        invite: &[u8],
        author: [u8; 32],
        now: u64,
    ) -> Result<TransportDescriptor> {
        let Self::Introduction(b) = self else {
            return Err(Invalid);
        };
        require((99..=2048).contains(&b.len()))?;
        let i = InternetInvite::decode(invite, now)?;
        let (data, tag) = b.split_at(b.len() - 32);
        require(constant_time_eq::constant_time_eq(&*proof(&i, data)?, tag))?;
        let d = read_transcript(data, i.invite_id, invite, now)?;
        require(d.target == i.identity.node_id() && d.receiving_key == author)?;
        Ok(d)
    }
    /// Call on the verified, accepted introduction.
    pub fn approval(&self, descriptor: &[u8], now: u64) -> Result<Self> {
        let Self::Introduction(b) = self else {
            return Err(Invalid);
        };
        let mut r = Reader(b);
        require(r.byte()? == 1)?;
        let id = r.array()?;
        r.take(32)?;
        let importer = TransportDescriptor::decode(r.sized()?, now)?;
        r.take(32)?;
        r.end()?;
        let d = TransportDescriptor::decode(descriptor, now)?;
        require(
            d.target == importer.identity.node_id() && d.identity.node_id() == importer.target,
        )?;
        Ok(Self::Approval(transcript(id, b, descriptor)?))
    }
    pub fn verify_approval(
        &self,
        invite: &[u8],
        intro: &Self,
        local: NodeId,
        author: [u8; 32],
        now: u64,
    ) -> Result<TransportDescriptor> {
        let Self::Approval(b) = self else {
            return Err(Invalid);
        };
        let Self::Introduction(original) = intro else {
            return Err(Invalid);
        };
        let i = InternetInvite::decode(invite, now)?;
        let d = read_transcript(b, i.invite_id, original, now)?;
        require(d.identity == i.identity && d.target == local && d.receiving_key == author)?;
        Ok(d)
    }
}
fn proof(i: &InternetInvite, b: &[u8]) -> Result<Secret> {
    let secret = i.secret.as_ref().ok_or(Invalid)?;
    Ok(crypto::hmac_sha256(secret, b)?)
}
fn transcript(id: [u8; 32], previous: &[u8], descriptor: &[u8]) -> Result<Vec<u8>> {
    require(descriptor.len() <= 2048 - 99)?;
    let mut b = vec![1];
    b.extend(id);
    b.extend(Sha256::digest(previous));
    b.extend((descriptor.len() as u16).to_be_bytes());
    b.extend(descriptor);
    Ok(b)
}
fn read_transcript(
    b: &[u8],
    id: [u8; 32],
    previous: &[u8],
    now: u64,
) -> Result<TransportDescriptor> {
    let mut r = Reader(b);
    require(
        r.byte()? == 1 && r.array::<32>()? == id && r.take(32)? == &Sha256::digest(previous)[..],
    )?;
    let d = r.sized()?;
    r.end()?;
    TransportDescriptor::decode(d, now)
}
