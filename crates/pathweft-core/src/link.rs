//! Pure Protected Links v1 handshake and transport-record state machine
//! (`docs/protected-links-spec.md`).
//!
//! No sockets, no threads, and no wall clocks. Every ephemeral secret is supplied by the caller
//! and sensitive buffers use `zeroize::Zeroizing` plus explicit `Drop` zeroization.

use crate::crypto::{
    AEAD_KEY_BYTES, AEAD_NONCE_BYTES, AEAD_TAG_BYTES, aead_decrypt, aead_encrypt, hkdf_sha256,
    x25519_dh, x25519_public,
};
use crate::{Identity, PublicKey};
use sha2::{Digest, Sha256};
use std::fmt;
use zeroize::{Zeroize, Zeroizing};

/// Protected Links protocol version byte.
pub const LINK_VERSION: u8 = 0x01;
/// Handshake Message 1 fixed wire length (`version || flags || e_I`).
pub const MSG1_BYTES: usize = 34;
/// Handshake Message 2 fixed wire length (`version || e_R || enc_auth_R`).
pub const MSG2_BYTES: usize = 178;
/// Handshake Message 3 fixed wire length (`enc_auth_I`).
pub const MSG3_BYTES: usize = 145;
/// Wire record length header (`ct_len: u16-BE`).
pub const RECORD_HEADER_BYTES: usize = 2;
/// Maximum application payload bytes inside one `DATA` record (matches `wire::MAX_FRAME_BYTES`).
pub const MAX_DATA_BYTES: usize = 32_768;
/// Minimum valid encrypted transport record body (`1` type byte + `16`-byte AEAD tag).
pub const MIN_RECORD_CT_BYTES: usize = 1 + AEAD_TAG_BYTES;
/// Maximum valid encrypted transport record body (`1` type byte + `MAX_DATA_BYTES` + `16`-byte tag).
pub const MAX_RECORD_CT_BYTES: usize = 1 + MAX_DATA_BYTES + AEAD_TAG_BYTES;
/// Maximum wire bytes of one transport record (`ct_len` header + `MAX_RECORD_CT_BYTES`).
pub const MAX_RECORD_WIRE_BYTES: usize = RECORD_HEADER_BYTES + MAX_RECORD_CT_BYTES;
/// Automatic per-direction rekey trigger: number of `DATA` records encrypted in the current epoch.
pub const REKEY_AFTER_RECORDS: u64 = 65_536;
/// Automatic per-direction rekey trigger: total `DATA` plaintext bytes encrypted in the epoch (64 MiB).
pub const REKEY_AFTER_BYTES: u64 = 67_108_864;

const AUTH_PT_BYTES: usize = 129;
const AUTH_ENC_BYTES: usize = AUTH_PT_BYTES + AEAD_TAG_BYTES;
const AUTH_MODE_ANON: u8 = 0x00;
const AUTH_MODE_PUBLIC: u8 = 0x01;

const RECORD_DATA: u8 = 0x01;
const RECORD_REKEY: u8 = 0x02;
const RECORD_CLOSE: u8 = 0x03;

const DIR_I2R: u8 = 0x00;
const DIR_R2I: u8 = 0x01;

const H1_DOMAIN: &[u8] = b"pathweft/link/h1/v1";
const HS_R_INFO: &[u8] = b"pathweft/link/hs-r/v1";
const AUTH_R_DOMAIN: &[u8] = b"pathweft/link/auth-r/v1";
const H2_DOMAIN: &[u8] = b"pathweft/link/h2/v1";
const HS_I_INFO: &[u8] = b"pathweft/link/hs-i/v1";
const AUTH_I_DOMAIN: &[u8] = b"pathweft/link/auth-i/v1";
const H3_DOMAIN: &[u8] = b"pathweft/link/h3/v1";
const KEYS_INFO: &[u8] = b"pathweft/link/keys/v1";
const REKEY_INFO: &[u8] = b"pathweft/link/rekey/v1";

const ZERO32: [u8; 32] = [0_u8; 32];
const ZERO128: [u8; 128] = [0_u8; 128];

/// Handshake role of the local endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Initiator,
    Responder,
}

/// Authentication configuration supplied when starting or accepting a protected link.
#[derive(Clone, Copy)]
pub struct LinkAuthConfig<'a> {
    pub identity: Option<&'a Identity>,
    pub public_relay: bool,
    pub expected_peer: Option<PublicKey>,
}

impl<'a> LinkAuthConfig<'a> {
    /// Anonymous personal-device link config (`public_relay = false`, no identity revealed).
    pub fn anonymous(expected_peer: Option<PublicKey>) -> Self {
        Self {
            identity: None,
            public_relay: false,
            expected_peer,
        }
    }

    /// Public-relay link config that proves `identity` during the handshake.
    pub fn public_relay(identity: &'a Identity, expected_peer: Option<PublicKey>) -> Self {
        Self {
            identity: Some(identity),
            public_relay: true,
            expected_peer,
        }
    }
}

impl fmt::Debug for LinkAuthConfig<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkAuthConfig")
            .field("has_identity", &self.identity.is_some())
            .field("public_relay", &self.public_relay)
            .field("expected_peer", &self.expected_peer)
            .finish()
    }
}

/// Errors returned by protected-link handshake or record operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("unsupported protected-link version byte 0x{0:02x}")]
    UnsupportedVersion(u8),
    #[error("unsupported protected-link flags byte 0x{0:02x}")]
    UnsupportedFlags(u8),
    #[error("public_relay mode requires a local identity")]
    MissingIdentity,
    #[error("invalid or low-order public or ephemeral key")]
    InvalidKey,
    #[error("protected-link authentication failed")]
    AuthFailed,
    #[error("peer identity did not match expected_peer")]
    PeerMismatch,
    #[error("record ciphertext length {0} outside {MIN_RECORD_CT_BYTES}..={MAX_RECORD_CT_BYTES}")]
    InvalidRecordLength(usize),
    #[error("DATA payload length {0} outside 1..={MAX_DATA_BYTES}")]
    InvalidPayloadLength(usize),
    #[error("malformed decrypted transport record")]
    MalformedRecord,
    #[error("unexpected consecutive or initial REKEY without preceding DATA")]
    UnexpectedRekey,
    #[error("transport epoch or record counter overflow")]
    CounterOverflow,
    #[error("protected link is cleanly closed")]
    Closed,
    #[error("protected link was aborted after an error")]
    Aborted,
    #[error("cryptographic primitive failure")]
    Crypto,
}

/// Outcome of opening one inbound transport record.
#[derive(Debug, PartialEq, Eq)]
pub enum LinkEvent {
    Data(Vec<u8>),
    Rekeyed,
    Closed,
}

/// Validates byte 0 of an incoming handshake stream before buffering the full `Msg 1`.
///
/// Legacy unprotected streams start with a `u32-BE` frame length in `1..=32,768` (`0x00`), so
/// passing byte 0 here fails immediately with `UnsupportedVersion(0x00)` without waiting.
pub fn check_msg1_prefix(first_byte: u8) -> Result<(), LinkError> {
    if first_byte != LINK_VERSION {
        return Err(LinkError::UnsupportedVersion(first_byte));
    }
    Ok(())
}

/// Parses and bounds-checks the 2-byte big-endian record ciphertext length before allocation.
pub fn validate_record_len(header: [u8; RECORD_HEADER_BYTES]) -> Result<usize, LinkError> {
    let ct_len = u16::from_be_bytes(header) as usize;
    if !(MIN_RECORD_CT_BYTES..=MAX_RECORD_CT_BYTES).contains(&ct_len) {
        return Err(LinkError::InvalidRecordLength(ct_len));
    }
    Ok(ct_len)
}

fn sha256_h1(msg1: &[u8; MSG1_BYTES], e_r: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(H1_DOMAIN);
    h.update([0x00]);
    h.update(msg1);
    h.update([LINK_VERSION]);
    h.update(e_r);
    h.finalize().into()
}

fn sha256_transcript(domain: &[u8], prev_hash: &[u8; 32], enc_auth: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(domain);
    h.update([0x00]);
    h.update(prev_hash);
    h.update(enc_auth);
    h.finalize().into()
}

type Key32 = Zeroizing<[u8; AEAD_KEY_BYTES]>;
type Nonce24 = Zeroizing<[u8; AEAD_NONCE_BYTES]>;
type HsKeyPair = (Key32, Nonce24);
type TrafficKeyPair = (Key32, Key32);

fn split_hkdf_56(salt: &[u8; 32], ikm: &[u8; 32], info: &[u8]) -> Result<HsKeyPair, LinkError> {
    let okm = hkdf_sha256(salt, ikm, info, AEAD_KEY_BYTES + AEAD_NONCE_BYTES)
        .map_err(|_| LinkError::Crypto)?;
    let mut key = Zeroizing::new([0_u8; AEAD_KEY_BYTES]);
    let mut nonce = Zeroizing::new([0_u8; AEAD_NONCE_BYTES]);
    key.copy_from_slice(&okm[..AEAD_KEY_BYTES]);
    nonce.copy_from_slice(&okm[AEAD_KEY_BYTES..]);
    Ok((key, nonce))
}

fn split_hkdf_64(
    salt: &[u8; 32],
    ikm: &[u8; 32],
    info: &[u8],
) -> Result<TrafficKeyPair, LinkError> {
    let okm = hkdf_sha256(salt, ikm, info, 64).map_err(|_| LinkError::Crypto)?;
    let mut first = Zeroizing::new([0_u8; 32]);
    let mut second = Zeroizing::new([0_u8; 32]);
    first.copy_from_slice(&okm[..32]);
    second.copy_from_slice(&okm[32..64]);
    Ok((first, second))
}

fn build_auth_payload(
    config: &LinkAuthConfig<'_>,
    domain: &[u8],
    transcript_hash: &[u8; 32],
) -> Result<Zeroizing<[u8; AUTH_PT_BYTES]>, LinkError> {
    let mut auth = Zeroizing::new([0_u8; AUTH_PT_BYTES]);
    if config.public_relay {
        let identity = config.identity.ok_or(LinkError::MissingIdentity)?;
        let pub_bytes = identity.public_key().to_bytes();
        let mut msg = [0_u8; 32 + 64];
        msg[..32].copy_from_slice(transcript_hash);
        msg[32..].copy_from_slice(&pub_bytes);
        let sig = identity.sign(domain, &msg).map_err(|_| LinkError::Crypto)?;
        auth[0] = AUTH_MODE_PUBLIC;
        auth[1..65].copy_from_slice(&pub_bytes);
        auth[65..129].copy_from_slice(&sig);
    } else {
        auth[0] = AUTH_MODE_ANON;
        // Remaining 128 bytes are already 0x00 (ZERO128).
    }
    Ok(auth)
}

fn verify_auth_payload(
    auth: &[u8],
    domain: &[u8],
    transcript_hash: &[u8; 32],
) -> Result<Option<PublicKey>, LinkError> {
    if auth.len() != AUTH_PT_BYTES {
        return Err(LinkError::AuthFailed);
    }
    match auth[0] {
        AUTH_MODE_ANON => {
            if auth[1..129] != ZERO128 {
                return Err(LinkError::AuthFailed);
            }
            Ok(None)
        }
        AUTH_MODE_PUBLIC => {
            let pub_bytes: [u8; 64] = auth[1..65].try_into().map_err(|_| LinkError::AuthFailed)?;
            let peer_key = PublicKey::from_bytes(&pub_bytes).map_err(|_| LinkError::InvalidKey)?;
            let sig: [u8; 64] = auth[65..129]
                .try_into()
                .map_err(|_| LinkError::AuthFailed)?;
            let mut msg = [0_u8; 32 + 64];
            msg[..32].copy_from_slice(transcript_hash);
            msg[32..].copy_from_slice(&pub_bytes);
            if !peer_key.verify(domain, &msg, &sig) {
                return Err(LinkError::AuthFailed);
            }
            Ok(Some(peer_key))
        }
        _ => Err(LinkError::AuthFailed),
    }
}

fn check_expected_peer(
    expected: Option<PublicKey>,
    actual: Option<PublicKey>,
) -> Result<(), LinkError> {
    if let Some(expected_pk) = expected
        && actual != Some(expected_pk)
    {
        return Err(LinkError::PeerMismatch);
    }
    Ok(())
}

/// Initiator state between sending `Msg 1` and receiving `Msg 2`.
pub struct InitiatorHandshake<'a> {
    config: LinkAuthConfig<'a>,
    sk_i: Zeroizing<[u8; 32]>,
    msg1: [u8; MSG1_BYTES],
}

impl fmt::Debug for InitiatorHandshake<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InitiatorHandshake")
            .field("config", &self.config)
            .field("sk_i", &"<redacted>")
            .finish()
    }
}

impl Drop for InitiatorHandshake<'_> {
    fn drop(&mut self) {
        self.sk_i.zeroize();
    }
}

impl<'a> InitiatorHandshake<'a> {
    /// Starts an outbound handshake using caller-supplied ephemeral X25519 secret `fresh_secret`.
    pub fn start(
        config: LinkAuthConfig<'a>,
        fresh_secret: [u8; 32],
    ) -> Result<(Self, [u8; MSG1_BYTES]), LinkError> {
        let sk_i = Zeroizing::new(fresh_secret);
        if config.public_relay && config.identity.is_none() {
            return Err(LinkError::MissingIdentity);
        }
        if *sk_i == ZERO32 {
            return Err(LinkError::InvalidKey);
        }
        let e_i = x25519_public(&sk_i).map_err(|_| LinkError::Crypto)?;
        if e_i == ZERO32 {
            return Err(LinkError::InvalidKey);
        }
        let mut msg1 = [0_u8; MSG1_BYTES];
        msg1[0] = LINK_VERSION;
        msg1[1] = 0x00;
        msg1[2..34].copy_from_slice(&e_i);
        Ok((Self { config, sk_i, msg1 }, msg1))
    }

    /// Processes `Msg 2`, verifies responder auth + `expected_peer` BEFORE constructing `Msg 3`,
    /// and returns `(session, msg3, responder_identity)`.
    pub fn finish(
        self,
        msg2: &[u8; MSG2_BYTES],
    ) -> Result<(LinkSession, [u8; MSG3_BYTES], Option<PublicKey>), LinkError> {
        if msg2[0] != LINK_VERSION {
            return Err(LinkError::UnsupportedVersion(msg2[0]));
        }
        let e_r: [u8; 32] = msg2[1..33].try_into().map_err(|_| LinkError::InvalidKey)?;
        if e_r == ZERO32 {
            return Err(LinkError::InvalidKey);
        }
        let enc_auth_r: &[u8; AUTH_ENC_BYTES] = msg2[33..178]
            .try_into()
            .map_err(|_| LinkError::AuthFailed)?;

        let dh = x25519_dh(&self.sk_i, &e_r).map_err(|_| LinkError::InvalidKey)?;
        let h1 = sha256_h1(&self.msg1, &e_r);
        let (k_hs_r, n_hs_r) = split_hkdf_56(&h1, &dh, HS_R_INFO)?;
        let auth_r = aead_decrypt(&k_hs_r, &n_hs_r, &h1, enc_auth_r.as_slice())
            .map_err(|_| LinkError::AuthFailed)?;
        let peer_identity = verify_auth_payload(&auth_r, AUTH_R_DOMAIN, &h1)?;
        // Verify pinned responder identity BEFORE building or returning Msg 3.
        check_expected_peer(self.config.expected_peer, peer_identity)?;

        let h2 = sha256_transcript(H2_DOMAIN, &h1, enc_auth_r);
        let (k_hs_i, n_hs_i) = split_hkdf_56(&h2, &dh, HS_I_INFO)?;
        let auth_i = build_auth_payload(&self.config, AUTH_I_DOMAIN, &h2)?;
        let enc_auth_i_vec = aead_encrypt(&k_hs_i, &n_hs_i, &h2, auth_i.as_slice())
            .map_err(|_| LinkError::Crypto)?;
        let msg3: [u8; MSG3_BYTES] = enc_auth_i_vec
            .as_slice()
            .try_into()
            .map_err(|_| LinkError::Crypto)?;

        let h3 = sha256_transcript(H3_DOMAIN, &h2, &msg3);
        let (k_i2r, k_r2i) = split_hkdf_64(&h3, &dh, KEYS_INFO)?;
        let session = LinkSession::new(h3, Role::Initiator, k_i2r, k_r2i, peer_identity);
        Ok((session, msg3, peer_identity))
    }
}

/// Responder state between sending `Msg 2` and receiving `Msg 3`.
pub struct ResponderHandshake {
    expected_peer: Option<PublicKey>,
    dh: Zeroizing<[u8; 32]>,
    h2: [u8; 32],
}

impl fmt::Debug for ResponderHandshake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResponderHandshake")
            .field("expected_peer", &self.expected_peer)
            .field("dh", &"<redacted>")
            .finish()
    }
}

impl Drop for ResponderHandshake {
    fn drop(&mut self) {
        self.dh.zeroize();
    }
}

impl ResponderHandshake {
    /// Validates `Msg 1`, derives ephemeral DH + handshake keys with `fresh_secret`, and returns
    /// `(pending_handshake, msg2)`. Ephemeral secret `fresh_secret` is zeroized before returning.
    pub fn accept(
        config: LinkAuthConfig<'_>,
        msg1: &[u8; MSG1_BYTES],
        fresh_secret: [u8; 32],
    ) -> Result<(Self, [u8; MSG2_BYTES]), LinkError> {
        let sk_r = Zeroizing::new(fresh_secret);
        check_msg1_prefix(msg1[0])?;
        if msg1[1] != 0x00 {
            return Err(LinkError::UnsupportedFlags(msg1[1]));
        }
        if config.public_relay && config.identity.is_none() {
            return Err(LinkError::MissingIdentity);
        }
        if *sk_r == ZERO32 {
            return Err(LinkError::InvalidKey);
        }
        let e_i: [u8; 32] = msg1[2..34].try_into().map_err(|_| LinkError::InvalidKey)?;
        if e_i == ZERO32 {
            return Err(LinkError::InvalidKey);
        }
        let e_r = x25519_public(&sk_r).map_err(|_| LinkError::Crypto)?;
        if e_r == ZERO32 {
            return Err(LinkError::InvalidKey);
        }
        let dh = x25519_dh(&sk_r, &e_i).map_err(|_| LinkError::InvalidKey)?;
        let h1 = sha256_h1(msg1, &e_r);
        let (k_hs_r, n_hs_r) = split_hkdf_56(&h1, &dh, HS_R_INFO)?;
        let auth_r = build_auth_payload(&config, AUTH_R_DOMAIN, &h1)?;
        let enc_auth_r = aead_encrypt(&k_hs_r, &n_hs_r, &h1, auth_r.as_slice())
            .map_err(|_| LinkError::Crypto)?;
        if enc_auth_r.len() != AUTH_ENC_BYTES {
            return Err(LinkError::Crypto);
        }
        let h2 = sha256_transcript(H2_DOMAIN, &h1, &enc_auth_r);

        let mut msg2 = [0_u8; MSG2_BYTES];
        msg2[0] = LINK_VERSION;
        msg2[1..33].copy_from_slice(&e_r);
        msg2[33..178].copy_from_slice(&enc_auth_r);

        Ok((
            Self {
                expected_peer: config.expected_peer,
                dh,
                h2,
            },
            msg2,
        ))
    }

    /// Processes `Msg 3`, checks optional `expected_peer`, derives traffic keys, and returns
    /// `(session, initiator_identity)`.
    pub fn finish(
        self,
        msg3: &[u8; MSG3_BYTES],
    ) -> Result<(LinkSession, Option<PublicKey>), LinkError> {
        let (k_hs_i, n_hs_i) = split_hkdf_56(&self.h2, &self.dh, HS_I_INFO)?;
        let auth_i = aead_decrypt(&k_hs_i, &n_hs_i, &self.h2, msg3.as_slice())
            .map_err(|_| LinkError::AuthFailed)?;
        let peer_identity = verify_auth_payload(&auth_i, AUTH_I_DOMAIN, &self.h2)?;
        check_expected_peer(self.expected_peer, peer_identity)?;

        let h3 = sha256_transcript(H3_DOMAIN, &self.h2, msg3);
        let (k_i2r, k_r2i) = split_hkdf_64(&h3, &self.dh, KEYS_INFO)?;
        // Responder encrypts on R->I (k_r2i) and decrypts on I->R (k_i2r).
        let session = LinkSession::new(h3, Role::Responder, k_r2i, k_i2r, peer_identity);
        Ok((session, peer_identity))
    }
}

struct DirectionState {
    dir_byte: u8,
    key: Zeroizing<[u8; AEAD_KEY_BYTES]>,
    epoch: u64,
    counter: u64,
    epoch_data_records: u64,
    epoch_data_bytes: u64,
}

impl Drop for DirectionState {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl DirectionState {
    fn new(dir_byte: u8, key: Zeroizing<[u8; AEAD_KEY_BYTES]>) -> Self {
        Self {
            dir_byte,
            key,
            epoch: 0,
            counter: 0,
            epoch_data_records: 0,
            epoch_data_bytes: 0,
        }
    }

    fn nonce(&self) -> [u8; AEAD_NONCE_BYTES] {
        let mut nonce = [0_u8; AEAD_NONCE_BYTES];
        nonce[0] = self.dir_byte;
        nonce[8..16].copy_from_slice(&self.epoch.to_be_bytes());
        nonce[16..24].copy_from_slice(&self.counter.to_be_bytes());
        nonce
    }

    fn seal_record(&mut self, record_type: u8, payload: &[u8]) -> Result<Vec<u8>, LinkError> {
        let pt_len = 1 + payload.len();
        let ct_len = pt_len + AEAD_TAG_BYTES;
        let ct_len_u16 =
            u16::try_from(ct_len).map_err(|_| LinkError::InvalidPayloadLength(payload.len()))?;
        let aad = ct_len_u16.to_be_bytes();
        let mut pt = Zeroizing::new(Vec::with_capacity(pt_len));
        pt.push(record_type);
        pt.extend_from_slice(payload);
        let nonce = self.nonce();
        let ct =
            aead_encrypt(&self.key, &nonce, &aad, pt.as_slice()).map_err(|_| LinkError::Crypto)?;
        self.counter = self
            .counter
            .checked_add(1)
            .ok_or(LinkError::CounterOverflow)?;
        let mut wire = Vec::with_capacity(RECORD_HEADER_BYTES + ct.len());
        wire.extend_from_slice(&aad);
        wire.extend_from_slice(&ct);
        Ok(wire)
    }

    fn rekey(&mut self) -> Result<(), LinkError> {
        let next_epoch = self
            .epoch
            .checked_add(1)
            .ok_or(LinkError::CounterOverflow)?;
        let next = hkdf_sha256(self.key.as_slice(), &[0x01], REKEY_INFO, AEAD_KEY_BYTES)
            .map_err(|_| LinkError::Crypto)?;
        self.key.zeroize();
        self.key.copy_from_slice(next.as_slice());
        self.epoch = next_epoch;
        self.counter = 0;
        self.epoch_data_records = 0;
        self.epoch_data_bytes = 0;
        Ok(())
    }
}

/// A value that is unique to one completed Protected Link: the hash of its handshake, which
/// includes both ephemeral public keys. It names the connection and does not authenticate a
/// peer. A proof signed over it is good on this connection only (E-7 part 2c, D-31).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LinkBinding([u8; 32]);

impl LinkBinding {
    pub(crate) fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Check whether a discovered first hop is a particular *pinned contact*. A transit
    /// neighbour cannot read either ID. The authenticated box binds the direction, both
    /// full key IDs and the current handshake; it grants no invitation or group rights.
    fn contact_check(&self, from: crate::NodeId, to: crate::NodeId, reply: bool) -> Vec<u8> {
        let mut body = b"pathweft/direct-contact/v1\0".to_vec();
        body.push(u8::from(reply));
        body.extend_from_slice(from.as_bytes());
        body.extend_from_slice(to.as_bytes());
        body.extend_from_slice(self.as_bytes());
        body
    }

    pub fn contact_probe(
        &self,
        me: &Identity,
        peer: PublicKey,
        reply: bool,
    ) -> Result<Vec<u8>, crate::Error> {
        let mut inner = me.id().as_bytes().to_vec();
        inner.extend(me.box_to(peer, &self.contact_check(me.id(), peer.node_id(), reply))?);
        crate::seal_anonymous(peer, &inner)
    }

    pub fn open_contact_probe(
        &self,
        me: &Identity,
        sealed: &[u8],
        pinned: impl FnOnce(crate::NodeId) -> Option<PublicKey>,
    ) -> Result<(PublicKey, bool), crate::Error> {
        let inner = me.open_anonymous(sealed)?;
        let (id, boxed) = inner
            .split_first_chunk::<32>()
            .ok_or(crate::Error::Crypto)?;
        let from = crate::NodeId(*id);
        let peer = pinned(from)
            .filter(|key| key.node_id() == from && from != me.id())
            .ok_or(crate::Error::Crypto)?;
        let body = me.box_from(peer, boxed)?;
        for reply in [false, true] {
            if body.as_slice() == self.contact_check(from, me.id(), reply) {
                return Ok((peer, reply));
            }
        }
        Err(crate::Error::Crypto)
    }

    /// For tests that need two distinct connections without a socket. Compiled only for tests
    /// and for the `test-support` feature, never into a normal build.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test(seed: u8) -> Self {
        Self([seed; 32])
    }
}

impl std::fmt::Debug for LinkBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LinkBinding(..)")
    }
}

/// Established Protected Links v1 stream session (not `Clone`, not `Serialize`).
pub struct LinkSession {
    transcript: [u8; 32],
    role: Role,
    peer_identity: Option<PublicKey>,
    send: DirectionState,
    recv: DirectionState,
    send_closed: bool,
    recv_closed: bool,
    aborted: bool,
    rekey_after_records: u64,
    rekey_after_bytes: u64,
}

impl fmt::Debug for LinkSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkSession")
            .field("role", &self.role)
            .field("peer_identity", &self.peer_identity)
            .field("send_epoch", &self.send.epoch)
            .field("recv_epoch", &self.recv.epoch)
            .field("send_closed", &self.send_closed)
            .field("recv_closed", &self.recv_closed)
            .field("aborted", &self.aborted)
            .finish()
    }
}

impl Drop for LinkSession {
    fn drop(&mut self) {
        self.send.key.zeroize();
        self.recv.key.zeroize();
    }
}

impl LinkSession {
    fn new(
        transcript: [u8; 32],
        role: Role,
        send_key: Zeroizing<[u8; AEAD_KEY_BYTES]>,
        recv_key: Zeroizing<[u8; AEAD_KEY_BYTES]>,
        peer_identity: Option<PublicKey>,
    ) -> Self {
        let (send_dir, recv_dir) = match role {
            Role::Initiator => (DIR_I2R, DIR_R2I),
            Role::Responder => (DIR_R2I, DIR_I2R),
        };
        Self {
            transcript,
            role,
            peer_identity,
            send: DirectionState::new(send_dir, send_key),
            recv: DirectionState::new(recv_dir, recv_key),
            send_closed: false,
            recv_closed: false,
            aborted: false,
            rekey_after_records: REKEY_AFTER_RECORDS,
            rekey_after_bytes: REKEY_AFTER_BYTES,
        }
    }

    pub fn role(&self) -> Role {
        self.role
    }

    /// The value unique to this connection. See [`LinkBinding`].
    pub fn binding(&self) -> LinkBinding {
        LinkBinding(self.transcript)
    }

    pub fn peer_identity(&self) -> Option<PublicKey> {
        self.peer_identity
    }

    pub fn send_epoch(&self) -> u64 {
        self.send.epoch
    }

    pub fn recv_epoch(&self) -> u64 {
        self.recv.epoch
    }

    pub fn is_send_closed(&self) -> bool {
        self.send_closed
    }

    pub fn is_peer_closed(&self) -> bool {
        self.recv_closed
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted
    }

    /// Zeroizes all session keys and refuses further record operations.
    pub fn abort(&mut self) {
        self.send.key.zeroize();
        self.recv.key.zeroize();
        self.aborted = true;
    }

    /// Encrypts one application frame into one wire `DATA` record (plus an automatic `REKEY` wire
    /// record immediately afterward when `epoch_data_records` or `epoch_data_bytes` reaches the
    /// epoch threshold).
    pub fn seal_data(&mut self, frame: &[u8]) -> Result<Vec<Vec<u8>>, LinkError> {
        if self.aborted {
            return Err(LinkError::Aborted);
        }
        if self.send_closed {
            return Err(LinkError::Closed);
        }
        if frame.is_empty() || frame.len() > MAX_DATA_BYTES {
            return Err(LinkError::InvalidPayloadLength(frame.len()));
        }
        if self.send.counter >= u64::MAX - 1 || self.send.epoch == u64::MAX {
            self.abort();
            return Err(LinkError::CounterOverflow);
        }

        let data_wire = match self.send.seal_record(RECORD_DATA, frame) {
            Ok(wire) => wire,
            Err(err) => {
                self.abort();
                return Err(err);
            }
        };
        self.send.epoch_data_records += 1;
        self.send.epoch_data_bytes = self
            .send
            .epoch_data_bytes
            .saturating_add(frame.len() as u64);

        if self.send.epoch_data_records >= self.rekey_after_records
            || self.send.epoch_data_bytes >= self.rekey_after_bytes
        {
            let rekey_wire = match self.send.seal_record(RECORD_REKEY, &[]) {
                Ok(wire) => wire,
                Err(err) => {
                    self.abort();
                    return Err(err);
                }
            };
            if let Err(err) = self.send.rekey() {
                self.abort();
                return Err(err);
            }
            return Ok(vec![data_wire, rekey_wire]);
        }

        Ok(vec![data_wire])
    }

    /// Encrypts an authenticated graceful `CLOSE` wire record and immediately zeroizes the sending
    /// key so no further records can be sent in this direction.
    pub fn seal_close(&mut self) -> Result<Vec<u8>, LinkError> {
        if self.aborted {
            return Err(LinkError::Aborted);
        }
        if self.send_closed {
            return Err(LinkError::Closed);
        }
        if self.send.counter == u64::MAX {
            self.abort();
            return Err(LinkError::CounterOverflow);
        }
        let wire = match self.send.seal_record(RECORD_CLOSE, &[]) {
            Ok(wire) => wire,
            Err(err) => {
                self.abort();
                return Err(err);
            }
        };
        self.send.key.zeroize();
        self.send_closed = true;
        Ok(wire)
    }

    /// Decrypts and validates one ciphertext-and-tag body (without the 2-byte `ct_len` header).
    /// Any error immediately zeroizes both direction keys and marks the session aborted.
    pub fn open_record(&mut self, ciphertext: &[u8]) -> Result<LinkEvent, LinkError> {
        if self.aborted {
            return Err(LinkError::Aborted);
        }
        if self.recv_closed {
            return Err(LinkError::Closed);
        }
        match self.open_record_inner(ciphertext) {
            Ok(event) => Ok(event),
            Err(err) => {
                self.abort();
                Err(err)
            }
        }
    }

    /// Convenience helper for parsing and authenticating a full wire record (`ct_len || ct_and_tag`).
    pub fn open_wire_record(&mut self, wire: &[u8]) -> Result<LinkEvent, LinkError> {
        if self.aborted {
            return Err(LinkError::Aborted);
        }
        if self.recv_closed {
            return Err(LinkError::Closed);
        }
        if wire.len() < RECORD_HEADER_BYTES {
            self.abort();
            return Err(LinkError::InvalidRecordLength(0));
        }
        let ct_len = match validate_record_len([wire[0], wire[1]]) {
            Ok(len) => len,
            Err(err) => {
                self.abort();
                return Err(err);
            }
        };
        if wire.len() - RECORD_HEADER_BYTES != ct_len {
            self.abort();
            return Err(LinkError::InvalidRecordLength(
                wire.len() - RECORD_HEADER_BYTES,
            ));
        }
        self.open_record(&wire[RECORD_HEADER_BYTES..])
    }

    fn open_record_inner(&mut self, ciphertext: &[u8]) -> Result<LinkEvent, LinkError> {
        if !(MIN_RECORD_CT_BYTES..=MAX_RECORD_CT_BYTES).contains(&ciphertext.len()) {
            return Err(LinkError::InvalidRecordLength(ciphertext.len()));
        }
        if self.recv.counter == u64::MAX {
            return Err(LinkError::CounterOverflow);
        }
        let aad = (ciphertext.len() as u16).to_be_bytes();
        let nonce = self.recv.nonce();
        let pt = aead_decrypt(&self.recv.key, &nonce, &aad, ciphertext)
            .map_err(|_| LinkError::AuthFailed)?;
        let (&record_type, payload) = pt.split_first().ok_or(LinkError::MalformedRecord)?;

        match record_type {
            RECORD_DATA => {
                if payload.is_empty() || payload.len() > MAX_DATA_BYTES {
                    return Err(LinkError::MalformedRecord);
                }
                self.recv.counter = self
                    .recv
                    .counter
                    .checked_add(1)
                    .ok_or(LinkError::CounterOverflow)?;
                self.recv.epoch_data_records += 1;
                self.recv.epoch_data_bytes = self
                    .recv
                    .epoch_data_bytes
                    .saturating_add(payload.len() as u64);
                Ok(LinkEvent::Data(payload.to_vec()))
            }
            RECORD_REKEY => {
                if !payload.is_empty() {
                    return Err(LinkError::MalformedRecord);
                }
                if self.recv.epoch_data_records == 0 {
                    return Err(LinkError::UnexpectedRekey);
                }
                self.recv.rekey()?;
                Ok(LinkEvent::Rekeyed)
            }
            RECORD_CLOSE => {
                if !payload.is_empty() {
                    return Err(LinkError::MalformedRecord);
                }
                self.send.key.zeroize();
                self.recv.key.zeroize();
                self.send_closed = true;
                self.recv_closed = true;
                Ok(LinkEvent::Closed)
            }
            _ => Err(LinkError::MalformedRecord),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_rekey_thresholds_for_test(&mut self, records: u64, bytes: u64) {
        self.rekey_after_records = records;
        self.rekey_after_bytes = bytes;
    }

    #[cfg(test)]
    pub(crate) fn set_send_counters_for_test(
        &mut self,
        epoch: u64,
        counter: u64,
        epoch_records: u64,
        epoch_bytes: u64,
    ) {
        self.send.epoch = epoch;
        self.send.counter = counter;
        self.send.epoch_data_records = epoch_records;
        self.send.epoch_data_bytes = epoch_bytes;
    }

    #[cfg(test)]
    pub(crate) fn set_recv_counters_for_test(
        &mut self,
        epoch: u64,
        counter: u64,
        epoch_records: u64,
    ) {
        self.recv.epoch = epoch;
        self.recv.counter = counter;
        self.recv.epoch_data_records = epoch_records;
    }

    #[cfg(test)]
    pub(crate) fn send_key_for_test(&self) -> [u8; AEAD_KEY_BYTES] {
        *self.send.key
    }

    #[cfg(test)]
    pub(crate) fn recv_key_for_test(&self) -> [u8; AEAD_KEY_BYTES] {
        *self.recv.key
    }
}

#[cfg(test)]
#[path = "link_tests.rs"]
mod tests;
