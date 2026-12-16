//! Double Ratchet session state machine (docs/forward-secrecy-spec.md, "Ratchet algorithm").
//!
//! A pure library: no clock, no internal randomness, no I/O. Every new DH secret is supplied by
//! the caller. `encrypt` and `decrypt` never mutate the session they are called on; they return
//! the advanced session, and `decrypt` returns one only if the message authenticated.

use crate::crypto::{
    AEAD_KEY_BYTES, AEAD_NONCE_BYTES, aead_decrypt, aead_encrypt, hkdf_sha256, hmac_sha256,
    x25519_dh, x25519_public,
};
use crate::{Identity, NodeId, PublicKey};
use serde::{Deserialize, Deserializer, Serialize};
use std::{collections::VecDeque, fmt};
use zeroize::{Zeroize, Zeroizing};

/// Most skipped message keys that one incoming message may create.
pub const MAX_SKIP: u32 = 1000;
/// Most skipped message keys a session stores; the oldest are dropped first.
pub const MAX_STORED_SKIPPED: usize = 2000;
/// Version written into (and required from) the serialised session.
pub const SESSION_VERSION: u32 = 1;
/// Length of the associated data: two full 64-byte public identities.
pub const AD_BYTES: usize = 128;

const ROOT_INFO: &[u8] = b"pathweft/ratchet/root/v1";
const MSG_INFO: &[u8] = b"pathweft/ratchet/msg/v1";
const INIT_INFO: &[u8] = b"pathweft/ratchet/init/v1";
const ZERO32: [u8; 32] = [0; 32];

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RatchetError {
    /// AEAD failure (forgery, duplicate, a key that was never stored or was dropped).
    #[error("message authentication failed")]
    Auth,
    /// One message would create more than MAX_SKIP skipped keys.
    #[error("too many skipped messages")]
    SkipLimit,
    /// Bad header bytes, counter overflow, DH failure, or an impossible state.
    #[error("malformed message or state")]
    Malformed,
    /// Encrypt before a sending chain exists.
    #[error("no sending chain yet")]
    NoChain,
}

impl RatchetError {
    /// The error name used in the cross-check transcript.
    pub fn name(self) -> &'static str {
        match self {
            RatchetError::Auth => "auth",
            RatchetError::SkipLimit => "skip_limit",
            RatchetError::Malformed => "malformed",
            RatchetError::NoChain => "no_chain",
        }
    }
}

impl From<crate::Error> for RatchetError {
    fn from(_: crate::Error) -> Self {
        RatchetError::Malformed
    }
}

/// First-flight data carried by every message until the sender has received a reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Init {
    pub ek_pub: [u8; 32],
    pub hello_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub ratchet_pub: [u8; 32],
    pub pn: u32,
    pub n: u32,
    pub init: Option<Init>,
}

impl Header {
    /// `HEADER_BYTES`: the canonical encoding, also the wire form of the header.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(82);
        out.extend_from_slice(&self.ratchet_pub);
        out.extend_from_slice(&self.pn.to_be_bytes());
        out.extend_from_slice(&self.n.to_be_bytes());
        match &self.init {
            None => out.push(0),
            Some(init) => {
                out.push(1);
                out.extend_from_slice(&init.ek_pub);
                match init.hello_id {
                    None => out.push(0),
                    Some(id) => {
                        out.push(1);
                        out.extend_from_slice(&id.to_be_bytes());
                    }
                }
            }
        }
        out
    }

    /// Strict parse: exact flags 0x00/0x01, no truncation, no trailing bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Header, RatchetError> {
        const FIXED: usize = 32 + 4 + 4 + 1;
        if bytes.len() < FIXED {
            return Err(RatchetError::Malformed);
        }
        let ratchet_pub: [u8; 32] = bytes[0..32]
            .try_into()
            .map_err(|_| RatchetError::Malformed)?;
        let pn = u32::from_be_bytes(
            bytes[32..36]
                .try_into()
                .map_err(|_| RatchetError::Malformed)?,
        );
        let n = u32::from_be_bytes(
            bytes[36..40]
                .try_into()
                .map_err(|_| RatchetError::Malformed)?,
        );
        let init = match bytes[40] {
            0 => {
                if bytes.len() != FIXED {
                    return Err(RatchetError::Malformed);
                }
                None
            }
            1 => {
                if bytes.len() < FIXED + 32 + 1 {
                    return Err(RatchetError::Malformed);
                }
                let ek_pub: [u8; 32] = bytes[41..73]
                    .try_into()
                    .map_err(|_| RatchetError::Malformed)?;
                let hello_id = match bytes[73] {
                    0 => {
                        if bytes.len() != 74 {
                            return Err(RatchetError::Malformed);
                        }
                        None
                    }
                    1 => {
                        if bytes.len() != 82 {
                            return Err(RatchetError::Malformed);
                        }
                        Some(u64::from_be_bytes(
                            bytes[74..82]
                                .try_into()
                                .map_err(|_| RatchetError::Malformed)?,
                        ))
                    }
                    _ => return Err(RatchetError::Malformed),
                };
                Some(Init { ek_pub, hello_id })
            }
            _ => return Err(RatchetError::Malformed),
        };
        Ok(Header {
            ratchet_pub,
            pn,
            n,
            init,
        })
    }
}

/// X25519 public key for a secret (base-point multiplication, RFC 7748).
///
/// # Panics
/// Only if libsodium cannot initialise, which the rest of the crate cannot survive either.
pub fn x25519_public_key(secret: &[u8; 32]) -> [u8; 32] {
    x25519_public(secret).expect("libsodium must initialise")
}

fn dh(secret: &[u8; 32], public: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>, RatchetError> {
    // An all-zero output (a low-order public key) is refused by x25519_dh.
    Ok(x25519_dh(secret, public)?)
}

fn array32(bytes: &[u8]) -> Result<Zeroizing<[u8; 32]>, RatchetError> {
    let array: [u8; 32] = bytes.try_into().map_err(|_| RatchetError::Malformed)?;
    Ok(Zeroizing::new(array))
}

type Key32 = Zeroizing<[u8; 32]>;
type KeyPair = (Key32, Key32);

/// `KDF_RK`: (new root key, chain key).
fn kdf_rk(rk: &[u8; 32], dh_out: &[u8; 32]) -> Result<KeyPair, RatchetError> {
    let out = hkdf_sha256(rk, dh_out, ROOT_INFO, 64)?;
    Ok((array32(&out[0..32])?, array32(&out[32..64])?))
}

/// `KDF_CK`: (message key, next chain key).
fn kdf_ck(ck: &[u8; 32]) -> Result<KeyPair, RatchetError> {
    let mk = hmac_sha256(ck, &[0x01])?;
    let next = hmac_sha256(ck, &[0x02])?;
    Ok((mk, next))
}

/// `MSG_KEYS`: (AEAD key, AEAD nonce).
fn msg_keys(
    mk: &[u8; 32],
) -> Result<(Zeroizing<[u8; AEAD_KEY_BYTES]>, [u8; AEAD_NONCE_BYTES]), RatchetError> {
    let okm = hkdf_sha256(&ZERO32, mk, MSG_INFO, 56)?;
    let key = array32(&okm[0..32])?;
    let nonce: [u8; AEAD_NONCE_BYTES] = okm[32..56]
        .try_into()
        .map_err(|_| RatchetError::Malformed)?;
    Ok((key, nonce))
}

fn aead_ad(ad: &[u8; AD_BYTES], header_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(AD_BYTES + header_bytes.len());
    out.extend_from_slice(ad);
    out.extend_from_slice(header_bytes);
    out
}

fn first_flight_sk(ikm_tail: &[&[u8; 32]]) -> Result<Zeroizing<[u8; 32]>, RatchetError> {
    let mut ikm = Zeroizing::new(Vec::with_capacity(32 * 4));
    ikm.extend_from_slice(&[0xFF; 32]);
    for part in ikm_tail {
        ikm.extend_from_slice(*part);
    }
    let sk = hkdf_sha256(&ZERO32, &ikm, INIT_INFO, 32)?;
    array32(&sk)
}

/// `SK` for the initiator A: `IK_A_sec`, `EK_A_sec`, B's identity public key and, when a hello key
/// is used, B's hello public key.
pub fn derive_sk_initiator(
    ik_a_sec: &[u8; 32],
    ek_a_sec: &[u8; 32],
    ik_b_pub: &[u8; 32],
    hello_b_pub: Option<[u8; 32]>,
) -> Result<Zeroizing<[u8; 32]>, RatchetError> {
    match hello_b_pub {
        Some(hk_b) => {
            let d1 = dh(ik_a_sec, &hk_b)?;
            let d2 = dh(ek_a_sec, ik_b_pub)?;
            let d3 = dh(ek_a_sec, &hk_b)?;
            first_flight_sk(&[&d1, &d2, &d3])
        }
        None => {
            let d1 = dh(ik_a_sec, ik_b_pub)?;
            let d2 = dh(ek_a_sec, ik_b_pub)?;
            first_flight_sk(&[&d1, &d2])
        }
    }
}

/// `SK` for the responder B, with the mirrored secrets.
pub fn derive_sk_responder(
    ik_b_sec: &[u8; 32],
    ik_a_pub: &[u8; 32],
    ek_a_pub: &[u8; 32],
    hello_b_sec: Option<[u8; 32]>,
) -> Result<Zeroizing<[u8; 32]>, RatchetError> {
    match hello_b_sec {
        Some(hk_b) => {
            let hk_b = Zeroizing::new(hk_b);
            let d1 = dh(&hk_b, ik_a_pub)?;
            let d2 = dh(ik_b_sec, ek_a_pub)?;
            let d3 = dh(&hk_b, ek_a_pub)?;
            first_flight_sk(&[&d1, &d2, &d3])
        }
        None => {
            let d1 = dh(ik_b_sec, ik_a_pub)?;
            let d2 = dh(ik_b_sec, ek_a_pub)?;
            first_flight_sk(&[&d1, &d2])
        }
    }
}

/// Accepts a first flight in one call: derives the responder's `SK` from the header's `init`
/// block, starts the responder session, decrypts the first message and returns the session only
/// if that message authenticates. A failed first delivery creates no session.
///
/// `hello_b_sec` must be the hello secret named by `init.hello_id` when that is `Some` (otherwise
/// `Malformed`); when `hello_id` is `None` the fallback is used and `ik_b_sec` is Bob's initial
/// ratchet secret. `ik_a_pub` is the X25519 half of the initiator's identity. The returned session
/// holds neither the identity nor the hello secret: the first decrypt replaces the initial
/// ratchet secret with `fresh_secret`.
pub fn accept_first_flight(
    ik_b_sec: &[u8; 32],
    hello_b_sec: Option<[u8; 32]>,
    ik_a_pub: &[u8; 32],
    ad: [u8; AD_BYTES],
    header: &Header,
    ciphertext: &[u8],
    fresh_secret: [u8; 32],
) -> Result<(Session, Zeroizing<Vec<u8>>), RatchetError> {
    let init = header.init.ok_or(RatchetError::Malformed)?;
    let (hello, ratchet_secret) = match init.hello_id {
        Some(_) => {
            let hello = Zeroizing::new(hello_b_sec.ok_or(RatchetError::Malformed)?);
            (Some(hello.clone()), hello)
        }
        None => (None, Zeroizing::new(*ik_b_sec)),
    };
    let sk = derive_sk_responder(
        ik_b_sec,
        ik_a_pub,
        &init.ek_pub,
        hello.as_ref().map(|secret| **secret),
    )?;
    let session = Session::init_bob(&sk, ad, *ratchet_secret)?;
    session.decrypt(header, ciphertext, fresh_secret)
}

/// The 128-byte associated data of a session: the two full public identities, the initiator's
/// (the sender of the first message) first, then the responder's. Both sides compute the same
/// value, so changing only the Ed25519 half of either identity changes it.
pub fn session_ad(initiator: &PublicKey, responder: &PublicKey) -> [u8; AD_BYTES] {
    let mut ad = [0_u8; AD_BYTES];
    ad[..64].copy_from_slice(&initiator.to_bytes());
    ad[64..].copy_from_slice(&responder.to_bytes());
    ad
}

const GROUP_SESSION_TAG: &[u8] = b"pathweft/group-ratchet/v1";

pub fn is_group_session_ad(ad: &[u8; AD_BYTES]) -> bool {
    ad.starts_with(GROUP_SESSION_TAG)
}

/// Use the same fixed-length storage as personal sessions. The group ID is literal and each
/// identity ID binds both of its public keys. The first field is a zero-padded domain and version.
pub fn group_session_ad(
    group: NodeId,
    initiator: &PublicKey,
    responder: &PublicKey,
) -> [u8; AD_BYTES] {
    group_session_ad_for_ids(group, initiator.node_id(), responder.node_id())
}

pub fn group_session_ad_for_ids(
    group: NodeId,
    initiator: NodeId,
    responder: NodeId,
) -> [u8; AD_BYTES] {
    let mut ad = [0; AD_BYTES];
    ad[..GROUP_SESSION_TAG.len()].copy_from_slice(GROUP_SESSION_TAG);
    ad[32..64].copy_from_slice(group.as_bytes());
    ad[64..96].copy_from_slice(initiator.as_bytes());
    ad[96..].copy_from_slice(responder.as_bytes());
    ad
}

/// Starts a session as the initiator (the sender of the first message) with `peer`: derives `SK`
/// from our identity secret, the fresh ephemeral `ek_secret` and the peer's identity and, if one
/// is held, hello key `(id, public key)`; the responder's initial ratchet key is that hello key or
/// else the peer's identity key. The returned session carries the first-flight `init` block until
/// the peer answers. The identity secret never leaves this crate; the caller supplies both fresh
/// secrets (no randomness here) and no message has been encrypted yet.
pub fn start_session(
    identity: &Identity,
    peer: PublicKey,
    hello: Option<(u64, [u8; 32])>,
    ek_secret: [u8; 32],
    ratchet_secret: [u8; 32],
) -> Result<Session, RatchetError> {
    start_session_with_ad(
        identity,
        peer,
        hello,
        ek_secret,
        ratchet_secret,
        session_ad(&identity.public_key(), &peer),
    )
}

pub fn start_group_session(
    identity: &Identity,
    peer: PublicKey,
    group: NodeId,
    hello: Option<(u64, [u8; 32])>,
    ek_secret: [u8; 32],
    ratchet_secret: [u8; 32],
) -> Result<Session, RatchetError> {
    start_session_with_ad(
        identity,
        peer,
        hello,
        ek_secret,
        ratchet_secret,
        group_session_ad(group, &identity.public_key(), &peer),
    )
}

fn start_session_with_ad(
    identity: &Identity,
    peer: PublicKey,
    hello: Option<(u64, [u8; 32])>,
    ek_secret: [u8; 32],
    ratchet_secret: [u8; 32],
    ad: [u8; AD_BYTES],
) -> Result<Session, RatchetError> {
    let ek_secret = Zeroizing::new(ek_secret);
    let ratchet_secret = Zeroizing::new(ratchet_secret);
    if peer.node_id() == identity.id() || hello.is_some_and(|(id, _)| id == 0) {
        return Err(RatchetError::Malformed);
    }
    let ik_b_pub = peer.enc_bytes();
    let hello_pub = hello.map(|(_, public)| public);
    let sk = derive_sk_initiator(identity.x25519_secret(), &ek_secret, &ik_b_pub, hello_pub)?;
    Session::init_alice(
        &sk,
        ad,
        hello_pub.unwrap_or(ik_b_pub),
        *ratchet_secret,
        Some(Init {
            ek_pub: x25519_public(&ek_secret)?,
            hello_id: hello.map(|(id, _)| id),
        }),
    )
}

/// [`accept_first_flight`] for a node: the responder side with `identity`, where `peer` is the
/// initiator (the sender). `hello_secret` must be the secret of the hello key named by the
/// header's `init.hello_id` when there is one. The associated data is built here, initiator
/// (`peer`) first.
pub fn accept_first_flight_for(
    identity: &Identity,
    peer: PublicKey,
    hello_secret: Option<[u8; 32]>,
    header: &Header,
    ciphertext: &[u8],
    fresh_secret: [u8; 32],
) -> Result<(Session, Zeroizing<Vec<u8>>), RatchetError> {
    accept_first_flight_with_ad(
        identity,
        peer,
        hello_secret,
        header,
        ciphertext,
        fresh_secret,
        session_ad(&peer, &identity.public_key()),
    )
}

pub fn accept_group_first_flight(
    identity: &Identity,
    peer: PublicKey,
    group: NodeId,
    hello_secret: Option<[u8; 32]>,
    header: &Header,
    ciphertext: &[u8],
    fresh_secret: [u8; 32],
) -> Result<(Session, Zeroizing<Vec<u8>>), RatchetError> {
    accept_first_flight_with_ad(
        identity,
        peer,
        hello_secret,
        header,
        ciphertext,
        fresh_secret,
        group_session_ad(group, &peer, &identity.public_key()),
    )
}

fn accept_first_flight_with_ad(
    identity: &Identity,
    peer: PublicKey,
    hello_secret: Option<[u8; 32]>,
    header: &Header,
    ciphertext: &[u8],
    fresh_secret: [u8; 32],
    ad: [u8; AD_BYTES],
) -> Result<(Session, Zeroizing<Vec<u8>>), RatchetError> {
    if peer.node_id() == identity.id() {
        return Err(RatchetError::Malformed);
    }
    accept_first_flight(
        identity.x25519_secret(),
        hello_secret,
        &peer.enc_bytes(),
        ad,
        header,
        ciphertext,
        fresh_secret,
    )
}

#[cfg(test)]
pub(crate) mod hook {
    //! Records every message key that was actually used by a successful encrypt or decrypt.
    use std::cell::RefCell;
    thread_local! {
        pub static ENCRYPTED: RefCell<Vec<[u8; 32]>> = const { RefCell::new(Vec::new()) };
        pub static DECRYPTED: RefCell<Vec<[u8; 32]>> = const { RefCell::new(Vec::new()) };
    }
}

/// A stored skipped message key. The session keeps each one in its own heap block (`Box`), so
/// growing or shifting the queue moves only pointers, and dropping the box wipes the key where it
/// lies (ratchet review K-2, PENDING S-22). Never move a key out of its box: copy it.
#[derive(Clone)]
struct SkippedKey {
    dh_pub: [u8; 32],
    n: u32,
    mk: Zeroizing<[u8; 32]>,
    /// E-23: when the key was made, in Unix milliseconds by the device's clock; 0 until the node
    /// stamps it (the ratchet itself never reads a clock). Public, not secret.
    made_ms: u64,
}

/// One side of a Double Ratchet conversation. Holds no identity or hello secrets. All secret
/// material is zeroized when the session is dropped.
#[derive(Clone)]
pub struct Session {
    dhs_sec: Zeroizing<[u8; 32]>,
    dhs_pub: [u8; 32],
    dhr: Option<[u8; 32]>,
    rk: Zeroizing<[u8; 32]>,
    cks: Option<Zeroizing<[u8; 32]>>,
    ckr: Option<Zeroizing<[u8; 32]>>,
    ns: u32,
    nr: u32,
    pn: u32,
    ad: [u8; AD_BYTES],
    /// Oldest first.
    skipped: VecDeque<Box<SkippedKey>>,
    init: Option<Init>,
    /// Not part of the specified state: set once a message has been decrypted on this session.
    received: bool,
    /// Set once a message authenticated on a receiving chain created by a DH step taken after we
    /// had already sent on the previous sending chain (the peer has answered our fresh key).
    confirmed: bool,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("ns", &self.ns)
            .field("nr", &self.nr)
            .field("pn", &self.pn)
            .field("skipped", &self.skipped.len())
            .field("secrets", &"<redacted>")
            .finish()
    }
}

impl Session {
    /// `InitAlice`: the sender of the first message.
    pub fn init_alice(
        sk: &[u8; 32],
        ad: [u8; AD_BYTES],
        bob_ratchet_pub: [u8; 32],
        fresh_secret: [u8; 32],
        init: Option<Init>,
    ) -> Result<Session, RatchetError> {
        let dhs_sec = Zeroizing::new(fresh_secret);
        let dhs_pub = x25519_public(&dhs_sec)?;
        let dh_out = dh(&dhs_sec, &bob_ratchet_pub)?;
        let (rk, cks) = kdf_rk(sk, &dh_out)?;
        Ok(Session {
            dhs_sec,
            dhs_pub,
            dhr: Some(bob_ratchet_pub),
            rk,
            cks: Some(cks),
            ckr: None,
            ns: 0,
            nr: 0,
            pn: 0,
            ad,
            skipped: VecDeque::new(),
            init,
            received: false,
            confirmed: false,
        })
    }

    /// `InitBob`: the receiver of the first message, with its initial ratchet secret (the hello
    /// secret when one was used, otherwise its identity secret). Private on purpose: the only
    /// public way to create a responder session is [`accept_first_flight`], which never returns a
    /// session that still holds that secret.
    fn init_bob(
        sk: &[u8; 32],
        ad: [u8; AD_BYTES],
        bob_ratchet_secret: [u8; 32],
    ) -> Result<Session, RatchetError> {
        let dhs_sec = Zeroizing::new(bob_ratchet_secret);
        let dhs_pub = x25519_public(&dhs_sec)?;
        Ok(Session {
            dhs_sec,
            dhs_pub,
            dhr: None,
            rk: Zeroizing::new(*sk),
            cks: None,
            ckr: None,
            ns: 0,
            nr: 0,
            pn: 0,
            ad,
            skipped: VecDeque::new(),
            init: None,
            received: false,
            confirmed: false,
        })
    }

    /// True once a message has been successfully decrypted on this session.
    pub fn is_established(&self) -> bool {
        self.received
    }

    /// True while the first-flight block is still attached to outgoing messages.
    pub fn has_init(&self) -> bool {
        self.init.is_some()
    }

    /// True once a message authenticated on a receiving chain created by a DH step taken while
    /// `Ns > 0` (we had already sent on the previous sending chain), i.e. the peer has answered
    /// our fresh ratchet key. A replayed first flight is never confirmed.
    pub fn confirmed(&self) -> bool {
        self.confirmed
    }

    pub fn init(&self) -> Option<Init> {
        self.init
    }

    /// True when a sending chain exists, so `encrypt` can succeed.
    pub fn can_send(&self) -> bool {
        self.cks.is_some()
    }

    pub fn skipped_len(&self) -> usize {
        self.skipped.len()
    }

    /// E-23: when each stored skipped key was made (0: not stamped yet), oldest first.
    pub fn skipped_made_ms(&self) -> Vec<u64> {
        self.skipped.iter().map(|entry| entry.made_ms).collect()
    }

    /// E-23: stamp every skipped key that has no time yet with `now_ms`. Returns how many were
    /// stamped. The caller passes a trusted wall clock only.
    pub fn stamp_skipped(&mut self, now_ms: u64) -> usize {
        let mut stamped = 0;
        for entry in self.skipped.iter_mut().filter(|entry| entry.made_ms == 0) {
            entry.made_ms = now_ms;
            stamped += 1;
        }
        stamped
    }

    /// E-23: drop every stamped skipped key made before `cutoff_ms`; keys not stamped yet stay.
    /// Each dropped box wipes its key. Returns how many were dropped.
    pub fn drop_skipped_made_before(&mut self, cutoff_ms: u64) -> usize {
        let before = self.skipped.len();
        self.skipped
            .retain(|entry| entry.made_ms == 0 || entry.made_ms >= cutoff_ms);
        before - self.skipped.len()
    }

    pub fn ns(&self) -> u32 {
        self.ns
    }

    pub fn nr(&self) -> u32 {
        self.nr
    }

    pub fn pn(&self) -> u32 {
        self.pn
    }

    /// Our current ratchet public key (the one placed in outgoing headers).
    pub fn ratchet_public(&self) -> [u8; 32] {
        self.dhs_pub
    }

    /// The peer's current ratchet public key, if one has been seen.
    pub fn remote_ratchet_public(&self) -> Option<[u8; 32]> {
        self.dhr
    }

    pub fn associated_data(&self) -> &[u8; AD_BYTES] {
        &self.ad
    }

    /// Encrypts one message. Returns the advanced session, the header and `ciphertext || tag`.
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<(Session, Header, Vec<u8>), RatchetError> {
        let cks = self.cks.as_ref().ok_or(RatchetError::NoChain)?;
        let ns_next = self.ns.checked_add(1).ok_or(RatchetError::Malformed)?;
        let (mk, cks_next) = kdf_ck(cks)?;
        let header = Header {
            ratchet_pub: self.dhs_pub,
            pn: self.pn,
            n: self.ns,
            init: self.init,
        };
        let ciphertext = aead_seal(&mk, &self.ad, &header.to_bytes(), plaintext)?;
        #[cfg(test)]
        hook::ENCRYPTED.with(|keys| keys.borrow_mut().push(*mk));
        let mut next = self.clone();
        next.cks = Some(cks_next);
        next.ns = ns_next;
        Ok((next, header, ciphertext))
    }

    /// Decrypts one message on a copy of the session. Returns the new session and the plaintext
    /// only if the message authenticated; on any error nothing is returned and `self` is
    /// untouched (it is never mutated). `fresh_secret` is used only if a DH ratchet step happens.
    pub fn decrypt(
        &self,
        header: &Header,
        ciphertext: &[u8],
        fresh_secret: [u8; 32],
    ) -> Result<(Session, Zeroizing<Vec<u8>>), RatchetError> {
        let fresh = Zeroizing::new(fresh_secret);
        let mut state = self.clone();
        let header_bytes = header.to_bytes();
        let lookup = state
            .skipped
            .iter()
            .position(|entry| entry.dh_pub == header.ratchet_pub && entry.n == header.n);
        let mut stepped_after_send = false;
        let mk = if let Some(index) = lookup {
            // Step 1: a stored skipped key (the oldest match if the label repeats).
            // Copied out; the box is dropped here and wipes the stored key in place.
            match state.skipped.remove(index) {
                Some(entry) => entry.mk.clone(),
                None => return Err(RatchetError::Malformed),
            }
        } else {
            // Step 2: a new ratchet public key starts a DH ratchet step.
            if state.dhr != Some(header.ratchet_pub) {
                if state.ckr.is_some() {
                    state.skip(header.pn)?;
                }
                stepped_after_send = state.ns > 0;
                state.dh_ratchet(header.ratchet_pub, &fresh)?;
            }
            // Step 3.
            state.skip(header.n)?;
            let ckr = state.ckr.as_ref().ok_or(RatchetError::Malformed)?;
            let nr_next = state.nr.checked_add(1).ok_or(RatchetError::Malformed)?;
            let (mk, ckr_next) = kdf_ck(ckr)?;
            state.ckr = Some(ckr_next);
            state.nr = nr_next;
            mk
        };
        let plaintext = aead_open(&mk, &state.ad, &header_bytes, ciphertext)?;
        #[cfg(test)]
        hook::DECRYPTED.with(|keys| keys.borrow_mut().push(*mk));
        // Step 4.
        state.init = None;
        state.received = true;
        state.confirmed |= stepped_after_send;
        Ok((state, plaintext))
    }

    /// `SKIP(until)`.
    fn skip(&mut self, until: u32) -> Result<(), RatchetError> {
        if until > self.nr && until - self.nr > MAX_SKIP {
            return Err(RatchetError::SkipLimit);
        }
        if self.ckr.is_none() && until > 0 {
            return Err(RatchetError::Malformed);
        }
        while self.nr < until {
            let ckr = self.ckr.as_ref().ok_or(RatchetError::Malformed)?;
            let dh_pub = self.dhr.ok_or(RatchetError::Malformed)?;
            let (mk, next) = kdf_ck(ckr)?;
            self.skipped.push_back(Box::new(SkippedKey {
                dh_pub,
                n: self.nr,
                mk,
                made_ms: 0,
            }));
            self.ckr = Some(next);
            self.nr += 1;
        }
        while self.skipped.len() > MAX_STORED_SKIPPED {
            self.skipped.pop_front();
        }
        Ok(())
    }

    /// `DHRatchet(new_dhr, fresh_secret)`.
    fn dh_ratchet(&mut self, new_dhr: [u8; 32], fresh: &[u8; 32]) -> Result<(), RatchetError> {
        let (rk_recv, ckr) = kdf_rk(&self.rk, &*dh(&self.dhs_sec, &new_dhr)?)?;
        let dhs_sec = Zeroizing::new(*fresh);
        let dhs_pub = x25519_public(&dhs_sec)?;
        let (rk_send, cks) = kdf_rk(&rk_recv, &*dh(&dhs_sec, &new_dhr)?)?;
        self.pn = self.ns;
        self.ns = 0;
        self.nr = 0;
        self.dhr = Some(new_dhr);
        self.rk = rk_send;
        self.ckr = Some(ckr);
        self.cks = Some(cks);
        self.dhs_sec = dhs_sec;
        self.dhs_pub = dhs_pub;
        Ok(())
    }
}

fn aead_seal(
    mk: &[u8; 32],
    ad: &[u8; AD_BYTES],
    header_bytes: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, RatchetError> {
    let (key, nonce) = msg_keys(mk)?;
    Ok(aead_encrypt(
        &key,
        &nonce,
        &aead_ad(ad, header_bytes),
        plaintext,
    )?)
}

fn aead_open(
    mk: &[u8; 32],
    ad: &[u8; AD_BYTES],
    header_bytes: &[u8],
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>, RatchetError> {
    let (key, nonce) = msg_keys(mk)?;
    aead_decrypt(&key, &nonce, &aead_ad(ad, header_bytes), ciphertext)
        .map_err(|_| RatchetError::Auth)
}

// ---- Serialisation ------------------------------------------------------------------------

fn required<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    // With deserialize_with serde no longer defaults a missing key to None, so the key must exist.
    Option::<T>::deserialize(deserializer)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InitJson {
    ek_pub: String,
    #[serde(deserialize_with = "required")]
    hello_id: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SkippedJson {
    dh_pub: String,
    n: u32,
    mk: String,
    /// E-23; absent (0) until the node stamps the key, so older files load unchanged.
    #[serde(default, skip_serializing_if = "is_zero")]
    made_ms: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl Drop for SkippedJson {
    fn drop(&mut self) {
        self.mk.zeroize();
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionJson {
    version: u32,
    dhs_sec: String,
    #[serde(deserialize_with = "required")]
    dhr: Option<String>,
    rk: String,
    #[serde(deserialize_with = "required")]
    cks: Option<String>,
    #[serde(deserialize_with = "required")]
    ckr: Option<String>,
    ns: u32,
    nr: u32,
    pn: u32,
    ad: String,
    skipped: Vec<SkippedJson>,
    #[serde(deserialize_with = "required")]
    init: Option<InitJson>,
    received: bool,
    confirmed: bool,
}

impl Drop for SessionJson {
    fn drop(&mut self) {
        self.dhs_sec.zeroize();
        self.rk.zeroize();
        if let Some(value) = self.cks.as_mut() {
            value.zeroize();
        }
        if let Some(value) = self.ckr.as_mut() {
            value.zeroize();
        }
    }
}

/// Strict lowercase hex of exactly `N` bytes.
fn unhex<const N: usize>(text: &str) -> Result<[u8; N], RatchetError> {
    if text.len() != N * 2
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(RatchetError::Malformed);
    }
    let mut out = [0_u8; N];
    hex::decode_to_slice(text, &mut out).map_err(|_| RatchetError::Malformed)?;
    Ok(out)
}

impl Session {
    /// The session as its JSON form (hex strings, wiped when dropped).
    fn to_parts(&self) -> SessionJson {
        SessionJson {
            version: SESSION_VERSION,
            dhs_sec: hex::encode(*self.dhs_sec),
            dhr: self.dhr.map(hex::encode),
            rk: hex::encode(*self.rk),
            cks: self.cks.as_ref().map(|key| hex::encode(**key)),
            ckr: self.ckr.as_ref().map(|key| hex::encode(**key)),
            ns: self.ns,
            nr: self.nr,
            pn: self.pn,
            ad: hex::encode(self.ad),
            skipped: self
                .skipped
                .iter()
                .map(|entry| SkippedJson {
                    dh_pub: hex::encode(entry.dh_pub),
                    n: entry.n,
                    mk: hex::encode(*entry.mk),
                    made_ms: entry.made_ms,
                })
                .collect(),
            init: self.init.map(|init| InitJson {
                ek_pub: hex::encode(init.ek_pub),
                hello_id: init.hello_id,
            }),
            received: self.received,
            confirmed: self.confirmed,
        }
    }

    /// Serialises the whole session (including secrets: keep the result private).
    pub fn to_json(&self) -> Zeroizing<String> {
        let json = self.to_parts();
        // Plain strings, numbers and options always serialise. Written into a buffer sized in
        // advance, so no reallocation leaves a copy of the secrets behind (review K-1, S-18).
        let mut bytes = crate::to_zeroizing_json(&json).unwrap_or_default();
        match String::from_utf8(std::mem::take(&mut *bytes)) {
            Ok(text) => Zeroizing::new(text),
            Err(error) => {
                // Unreachable (serde_json writes UTF-8); wipe the bytes anyway.
                error.into_bytes().zeroize();
                Zeroizing::new(String::new())
            }
        }
    }

    /// Strict parse of `to_json` output: version 1, exact lengths, lowercase hex, counts within the
    /// limits, no missing and no unknown fields.
    pub fn from_json(text: &str) -> Result<Session, RatchetError> {
        let json: SessionJson = serde_json::from_str(text).map_err(|_| RatchetError::Malformed)?;
        Self::from_parts(&json)
    }

    /// The checks of [`Session::from_json`], on an already parsed JSON form.
    fn from_parts(json: &SessionJson) -> Result<Session, RatchetError> {
        if json.version != SESSION_VERSION || json.skipped.len() > MAX_STORED_SKIPPED {
            return Err(RatchetError::Malformed);
        }
        let dhs_sec = Zeroizing::new(unhex::<32>(&json.dhs_sec)?);
        let dhs_pub = x25519_public(&dhs_sec)?;
        let secret = |text: &Option<String>| -> Result<Option<Zeroizing<[u8; 32]>>, RatchetError> {
            text.as_deref()
                .map(|text| unhex::<32>(text).map(Zeroizing::new))
                .transpose()
        };
        let mut skipped = VecDeque::with_capacity(json.skipped.len());
        for entry in &json.skipped {
            skipped.push_back(Box::new(SkippedKey {
                dh_pub: unhex::<32>(&entry.dh_pub)?,
                n: entry.n,
                mk: Zeroizing::new(unhex::<32>(&entry.mk)?),
                made_ms: entry.made_ms,
            }));
        }
        let init = match &json.init {
            None => None,
            Some(init) => Some(Init {
                ek_pub: unhex::<32>(&init.ek_pub)?,
                hello_id: init.hello_id,
            }),
        };
        Ok(Session {
            dhs_sec,
            dhs_pub,
            dhr: json.dhr.as_deref().map(unhex::<32>).transpose()?,
            rk: Zeroizing::new(unhex::<32>(&json.rk)?),
            cks: secret(&json.cks)?,
            ckr: secret(&json.ckr)?,
            ns: json.ns,
            nr: json.nr,
            pn: json.pn,
            ad: unhex::<AD_BYTES>(&json.ad)?,
            skipped,
            init,
            received: json.received,
            confirmed: json.confirmed,
        })
    }
}

/// The same JSON object as [`Session::to_json`], written or read in place inside a larger
/// document, so a containing file never holds the session as an escaped string (review K-1, part 2,
/// PENDING S-18). Reading applies every check of [`Session::from_json`]. Secret: keep the output
/// private.
impl Serialize for Session {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_parts().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Session {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let json = SessionJson::deserialize(deserializer)?;
        Session::from_parts(&json).map_err(|_| serde::de::Error::custom("invalid ratchet session"))
    }
}

/// Largest session accepted in the old string form (the measured worst case is about 360 KB).
const MAX_STORED_JSON_BYTES: usize = 512 * 1024;

/// Reads a session stored inside a larger document: the JSON object written by [`Session`]'s
/// `Serialize`, or, in files written before review K-1 part 2 (PENDING S-18), [`Session::to_json`]
/// output as an escaped string. Returns the session and whether it was the old string form. The
/// old form's un-escaped copy passes through the parser's scratch buffer, which is freed unwiped;
/// the object form is read in place.
pub fn deserialize_stored<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<(Session, bool), D::Error> {
    struct Stored;
    impl<'de> serde::de::Visitor<'de> for Stored {
        type Value = (Session, bool);

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a ratchet session object, or its JSON as a string")
        }

        fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
            let session = Session::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
            Ok((session, false))
        }

        fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Self::Value, E> {
            if text.len() > MAX_STORED_JSON_BYTES {
                return Err(E::custom("ratchet state too large"));
            }
            let session = Session::from_json(text)
                .map_err(|_| E::custom("invalid stored ratchet session"))?;
            Ok((session, true))
        }

        fn visit_string<E: serde::de::Error>(self, text: String) -> Result<Self::Value, E> {
            let text = Zeroizing::new(text);
            self.visit_str(&text)
        }
    }
    deserializer.deserialize_any(Stored)
}

#[cfg(test)]
#[path = "ratchet_tests.rs"]
mod tests;
