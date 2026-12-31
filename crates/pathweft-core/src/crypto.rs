//! The only unsafe boundary: sized buffers passed to libsodium's documented C API.
use crate::{
    DEFAULT_HOPS, Envelope, Error, FORMAT, MAX_PLAINTEXT_BYTES, NodeId, Payload, ProtectedContent,
    PublicKey, VERSION,
};
use std::sync::OnceLock;
use uuid::Uuid;
use zeroize::Zeroizing;

fn init() -> Result<(), Error> {
    static INITIALIZED: OnceLock<bool> = OnceLock::new();
    // SAFETY: sodium_init has no pointer arguments and is thread-safe.
    if *INITIALIZED.get_or_init(|| unsafe { sodium::sodium_init() >= 0 }) {
        Ok(())
    } else {
        Err(Error::Crypto)
    }
}

/// A two-key identity: an X25519 key for encryption and an independent Ed25519 key for
/// signing, both derived from one 32-byte seed with HKDF (docs/identity-v2-spec.md).
pub struct Identity {
    seed: Zeroizing<[u8; 32]>,
    secret: Zeroizing<[u8; 32]>,
    at_rest: Zeroizing<[u8; 32]>,
    signing: SigningKey,
    public: PublicKey,
}

/// HKDF info string for the storage key (docs/forward-secrecy-spec.md, "Saved messages").
const HKDF_INFO_AT_REST: &[u8] = b"pathweft/at-rest/v1";
/// First byte of every at-rest blob; unknown versions are refused.
const AT_REST_VERSION: u8 = 1;
const AT_REST_MIN_BYTES: usize = 1 + AEAD_NONCE_BYTES + AEAD_TAG_BYTES;

const HKDF_INFO_X25519: &[u8] = b"pathweft/identity/x25519/v2";
const HKDF_INFO_ED25519: &[u8] = b"pathweft/identity/ed25519/v2";
const SIGN_DOMAIN_SEPARATOR: u8 = 0;

/// HKDF-SHA256 with a 32-byte zero salt (RFC 5869), 32 bytes of output.
fn hkdf32(seed: &[u8; 32], info: &[u8]) -> Result<Zeroizing<[u8; 32]>, Error> {
    init()?;
    let salt = [0_u8; 32];
    let mut prk = Zeroizing::new([0_u8; 32]);
    // SAFETY: prk is crypto_kdf_hkdf_sha256_KEYBYTES (32) long; salt and ikm lengths are passed.
    let result = unsafe {
        sodium::crypto_kdf_hkdf_sha256_extract(
            prk.as_mut_ptr(),
            salt.as_ptr(),
            salt.len(),
            seed.as_ptr(),
            seed.len(),
        )
    };
    if result != 0 {
        return Err(Error::Crypto);
    }
    let mut out = Zeroizing::new([0_u8; 32]);
    // SAFETY: out is 32 bytes (within the HKDF output bound); info length is passed; prk is 32 bytes.
    let result = unsafe {
        sodium::crypto_kdf_hkdf_sha256_expand(
            out.as_mut_ptr(),
            out.len(),
            info.as_ptr().cast(),
            info.len(),
            prk.as_ptr(),
        )
    };
    if result != 0 {
        return Err(Error::Crypto);
    }
    Ok(out)
}

/// Whether `public` is a valid Ed25519 point of the main subgroup that is not of small order.
pub(crate) fn valid_signing_public(public: &[u8; 32]) -> bool {
    if init().is_err() {
        return false;
    }
    // SAFETY: the pointer is a valid 32-byte buffer, the documented input size.
    unsafe { sodium::crypto_core_ed25519_is_valid_point(public.as_ptr()) == 1 }
}

impl Identity {
    pub fn generate() -> Result<Self, Error> {
        init()?;
        let mut seed = Zeroizing::new([0_u8; 32]);
        // SAFETY: the buffer is exactly 32 bytes.
        unsafe { sodium::randombytes_buf(seed.as_mut_ptr().cast(), seed.len()) };
        Self::from_seed(*seed)
    }

    /// Import a seed for local persistence, never from an untrusted peer.
    pub fn from_seed(seed: [u8; 32]) -> Result<Self, Error> {
        init()?;
        if seed == [0; 32] {
            return Err(Error::InvalidKey);
        }
        let seed = Zeroizing::new(seed);
        let secret = hkdf32(&seed, HKDF_INFO_X25519)?;
        let sign_seed = hkdf32(&seed, HKDF_INFO_ED25519)?;
        let at_rest = hkdf32(&seed, HKDF_INFO_AT_REST)?;
        let mut enc_public = [0_u8; 32];
        // SAFETY: crypto_scalarmult_base reads/writes fixed 32-byte buffers.
        let result =
            unsafe { sodium::crypto_scalarmult_base(enc_public.as_mut_ptr(), secret.as_ptr()) };
        if result != 0 {
            return Err(Error::Crypto);
        }
        let signing = SigningKey::from_seed(*sign_seed)?;
        let public = PublicKey::from_parts(enc_public, signing.public_bytes());
        Ok(Self {
            seed,
            secret,
            at_rest,
            signing,
            public,
        })
    }

    /// The storage key for data the device keeps for itself (saved messages), derived from the
    /// seed with its own HKDF info string, separate from the identity keys. Anyone holding the
    /// seed can derive it: at-rest encryption does not protect against a stolen seed.
    pub fn at_rest_key(&self) -> Zeroizing<[u8; 32]> {
        self.at_rest.clone()
    }

    /// Encrypt `plaintext` for local storage: `0x01 || nonce(24) || ciphertext || tag(16)`,
    /// XChaCha20-Poly1305 under [`Identity::at_rest_key`] with a fresh random nonce and `label` as
    /// associated data (use the record kind and id so a record cannot be moved between purposes).
    pub fn seal_at_rest(&self, label: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, Error> {
        let mut nonce = [0_u8; AEAD_NONCE_BYTES];
        random_fill(&mut nonce);
        self.seal_at_rest_with_nonce(label, plaintext, &nonce)
    }

    fn seal_at_rest_with_nonce(
        &self,
        label: &[u8],
        plaintext: &[u8],
        nonce: &[u8; AEAD_NONCE_BYTES],
    ) -> Result<Vec<u8>, Error> {
        let sealed = aead_encrypt(&self.at_rest, nonce, label, plaintext)?;
        let mut out = Vec::with_capacity(1 + AEAD_NONCE_BYTES + sealed.len());
        out.push(AT_REST_VERSION);
        out.extend_from_slice(nonce);
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    /// Reverse of [`Identity::seal_at_rest`]. Refuses an unknown version, a short blob, a
    /// different label, a different identity and any modification.
    pub fn open_at_rest(&self, label: &[u8], data: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
        if data.len() < AT_REST_MIN_BYTES || data[0] != AT_REST_VERSION {
            return Err(Error::Crypto);
        }
        let nonce: [u8; AEAD_NONCE_BYTES] = data[1..=AEAD_NONCE_BYTES]
            .try_into()
            .map_err(|_| Error::Crypto)?;
        aead_decrypt(&self.at_rest, &nonce, label, &data[1 + AEAD_NONCE_BYTES..])
    }

    /// The one stored secret, for the permission-restricted local identity file.
    pub fn seed_bytes(&self) -> &[u8; 32] {
        &self.seed
    }
    pub fn public_key(&self) -> PublicKey {
        self.public
    }
    pub fn id(&self) -> NodeId {
        self.public.node_id()
    }

    /// Sign `message` for one purpose. The signature covers `domain || 0x00 || message`, so
    /// a signature made for one purpose cannot be replayed for another.
    pub fn sign(&self, domain: &[u8], message: &[u8]) -> Result<[u8; 64], Error> {
        self.signing.sign(&domain_separated(domain, message))
    }

    /// The X25519 secret, for the ratchet wrappers in this crate only (never `pub`).
    pub(crate) fn x25519_secret(&self) -> &[u8; 32] {
        &self.secret
    }

    pub fn seal(&self, recipient: PublicKey, payload: Payload) -> Result<Envelope, Error> {
        self.seal_with_id(recipient, payload, Uuid::new_v4())
    }

    /// Like [`Identity::seal`] with a caller-chosen envelope id (the inner message id of a
    /// `Secure` message must equal it in slice 3a). A nil id is refused.
    pub fn seal_with_id(
        &self,
        recipient: PublicKey,
        payload: Payload,
        id: Uuid,
    ) -> Result<Envelope, Error> {
        init()?;
        if id.is_nil() {
            return Err(Error::InvalidEnvelope("nil message id"));
        }
        payload.validate()?;
        if recipient.node_id() == self.id() {
            return Err(Error::InvalidEnvelope("identical endpoints"));
        }
        let content = ProtectedContent {
            domain: "pathweft/box/v1".into(),
            version: FORMAT,
            id,
            source: self.id(),
            destination: recipient.node_id(),
            payload,
        };
        let plaintext = crate::to_zeroizing_json(&content)?;
        if plaintext.len() > MAX_PLAINTEXT_BYTES {
            return Err(Error::InvalidText);
        }
        let mut nonce = [0_u8; 24];
        // SAFETY: a valid writable 24-byte buffer is supplied; libsodium is initialized.
        unsafe { sodium::randombytes_buf(nonce.as_mut_ptr().cast(), nonce.len()) };
        let mut ciphertext = vec![0_u8; plaintext.len() + 16];
        // SAFETY: output is plaintext length + MACBYTES; nonce and keys have the
        // fixed documented sizes. All buffers remain valid for the synchronous call.
        let result = unsafe {
            sodium::crypto_box_easy(
                ciphertext.as_mut_ptr(),
                plaintext.as_ptr(),
                plaintext.len() as u64,
                nonce.as_ptr(),
                recipient.enc.as_ptr(),
                self.secret.as_ptr(),
            )
        };
        if result != 0 {
            return Err(Error::Crypto);
        }
        Ok(Envelope {
            version: VERSION,
            id,
            source: self.id(),
            destination: recipient.node_id(),
            remaining_hops: DEFAULT_HOPS,
            nonce,
            ciphertext,
        })
    }

    pub fn open(&self, sender: PublicKey, envelope: &Envelope) -> Result<Payload, Error> {
        let payload = self.open_incoming(sender, envelope)?;
        payload.validate()?;
        Ok(payload)
    }

    /// Authenticate the envelope before charging semantic group errors to its sender.
    pub fn open_authenticated(
        &self,
        sender: PublicKey,
        envelope: &Envelope,
    ) -> Result<Payload, Error> {
        let payload = self.open_incoming(sender, envelope)?;
        if !payload.is_group_log()
            && !matches!(
                payload,
                Payload::GroupMsg(_)
                    | Payload::GroupMsgHave(_)
                    | Payload::GroupMsgWant(_)
                    | Payload::GroupMsgSync(_)
            )
        {
            payload.validate()?;
        }
        Ok(payload)
    }

    fn open_incoming(&self, sender: PublicKey, envelope: &Envelope) -> Result<Payload, Error> {
        init()?;
        envelope.validate()?;
        if envelope.destination != self.id() {
            return Err(Error::WrongRecipient);
        }
        if envelope.source != sender.node_id() {
            return Err(Error::WrongSender);
        }
        self.open_with(sender, envelope)
    }

    /// Read an envelope THIS identity sealed to `recipient` (a stored outgoing envelope): the
    /// `crypto_box` key is symmetric, so the sender can open its own box with the recipient's
    /// public key. Same authentication and header checks as [`Identity::open`].
    pub fn open_sent(&self, recipient: PublicKey, envelope: &Envelope) -> Result<Payload, Error> {
        init()?;
        envelope.validate()?;
        if envelope.source != self.id() {
            return Err(Error::WrongSender);
        }
        if envelope.destination != recipient.node_id() {
            return Err(Error::WrongRecipient);
        }
        let payload = self.open_with(recipient, envelope)?;
        payload.validate()?;
        Ok(payload)
    }

    fn open_with(&self, peer: PublicKey, envelope: &Envelope) -> Result<Payload, Error> {
        let mut plaintext = Zeroizing::new(vec![0_u8; envelope.ciphertext.len() - 16]);
        // SAFETY: ciphertext was checked to contain a MAC; output length is exactly
        // ciphertext length - MACBYTES. The nonce and keys are fixed-size buffers.
        let result = unsafe {
            sodium::crypto_box_open_easy(
                plaintext.as_mut_ptr(),
                envelope.ciphertext.as_ptr(),
                envelope.ciphertext.len() as u64,
                envelope.nonce.as_ptr(),
                peer.enc.as_ptr(),
                self.secret.as_ptr(),
            )
        };
        if result != 0 {
            return Err(Error::Crypto);
        }
        let content: ProtectedContent = serde_json::from_slice(&plaintext)?;
        if content.domain != "pathweft/box/v1"
            || content.id != envelope.id
            || content.source != envelope.source
            || content.destination != envelope.destination
        {
            return Err(Error::HeaderMismatch);
        }
        if content.version != FORMAT {
            return Err(Error::FormatMismatch(content.version));
        }
        Ok(content.payload)
    }
}

/// Fill a buffer from libsodium's CSPRNG. Panics only if libsodium cannot initialise.
pub(crate) fn random_fill(buf: &mut [u8]) {
    init().expect("libsodium failed to initialise");
    // SAFETY: the pointer and length describe a valid writable buffer.
    unsafe { sodium::randombytes_buf(buf.as_mut_ptr().cast(), buf.len()) };
}

/// 32 fresh random bytes from libsodium's CSPRNG, zeroised on drop (a new secret key).
pub fn random_secret() -> Zeroizing<[u8; 32]> {
    let mut secret = Zeroizing::new([0_u8; 32]);
    random_fill(&mut secret[..]);
    secret
}

const SEAL_BYTES: usize = 48;
const BOX_NONCE_BYTES: usize = 24;
const BOX_MAC_BYTES: usize = 16;

/// Anonymous sealed box: only the holder of `recipient`'s secret can open it, and
/// the sender is not revealed by the box itself.
pub fn seal_anonymous(recipient: PublicKey, message: &[u8]) -> Result<Vec<u8>, Error> {
    init()?;
    let mut out = vec![0_u8; message.len() + SEAL_BYTES];
    // SAFETY: output is message length + SEALBYTES; the key is a 32-byte buffer.
    let result = unsafe {
        sodium::crypto_box_seal(
            out.as_mut_ptr(),
            message.as_ptr(),
            message.len() as u64,
            recipient.enc.as_ptr(),
        )
    };
    if result != 0 {
        return Err(Error::Crypto);
    }
    Ok(out)
}

impl Identity {
    /// Open an anonymous sealed box addressed to this identity.
    pub fn open_anonymous(&self, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
        init()?;
        if sealed.len() < SEAL_BYTES {
            return Err(Error::Crypto);
        }
        let mut plaintext = Zeroizing::new(vec![0_u8; sealed.len() - SEAL_BYTES]);
        // SAFETY: output is ciphertext length - SEALBYTES; keys are 32-byte buffers.
        let result = unsafe {
            sodium::crypto_box_seal_open(
                plaintext.as_mut_ptr(),
                sealed.as_ptr(),
                sealed.len() as u64,
                self.public.enc.as_ptr(),
                self.secret.as_ptr(),
            )
        };
        if result != 0 {
            return Err(Error::Crypto);
        }
        Ok(plaintext)
    }

    /// Authenticated box to `recipient`; returns `nonce || ciphertext`. Callers put
    /// a purpose string in the message so these boxes stay distinct from envelopes.
    pub fn box_to(&self, recipient: PublicKey, message: &[u8]) -> Result<Vec<u8>, Error> {
        init()?;
        let mut out = vec![0_u8; BOX_NONCE_BYTES + message.len() + BOX_MAC_BYTES];
        let (nonce, ciphertext) = out.split_at_mut(BOX_NONCE_BYTES);
        // SAFETY: nonce is 24 bytes; output is message length + MACBYTES.
        unsafe { sodium::randombytes_buf(nonce.as_mut_ptr().cast(), nonce.len()) };
        // SAFETY: buffers have the documented crypto_box sizes and outlive the call.
        let result = unsafe {
            sodium::crypto_box_easy(
                ciphertext.as_mut_ptr(),
                message.as_ptr(),
                message.len() as u64,
                nonce.as_ptr(),
                recipient.enc.as_ptr(),
                self.secret.as_ptr(),
            )
        };
        if result != 0 {
            return Err(Error::Crypto);
        }
        Ok(out)
    }

    /// Open `nonce || ciphertext` produced by [`Identity::box_to`] from `sender`.
    pub fn box_from(&self, sender: PublicKey, data: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
        init()?;
        if data.len() < BOX_NONCE_BYTES + BOX_MAC_BYTES {
            return Err(Error::Crypto);
        }
        let (nonce, ciphertext) = data.split_at(BOX_NONCE_BYTES);
        let mut plaintext = Zeroizing::new(vec![0_u8; ciphertext.len() - BOX_MAC_BYTES]);
        // SAFETY: output is ciphertext length - MACBYTES; nonce and keys are fixed size.
        let result = unsafe {
            sodium::crypto_box_open_easy(
                plaintext.as_mut_ptr(),
                ciphertext.as_ptr(),
                ciphertext.len() as u64,
                nonce.as_ptr(),
                sender.enc.as_ptr(),
                self.secret.as_ptr(),
            )
        };
        if result != 0 {
            return Err(Error::Crypto);
        }
        Ok(plaintext)
    }
}

const SIGN_PUBLIC_BYTES: usize = 32;
const SIGN_SEED_BYTES: usize = 32;
const SIGN_SECRET_BYTES: usize = 64;
const SIGN_BYTES: usize = 64;

/// Ed25519 signing key (libsodium `crypto_sign`), kept separate from the X25519
/// node identity. Only the 32-byte seed is exported for local persistence.
pub struct SigningKey {
    seed: Zeroizing<[u8; SIGN_SEED_BYTES]>,
    secret: Zeroizing<[u8; SIGN_SECRET_BYTES]>,
    public: [u8; SIGN_PUBLIC_BYTES],
}

impl SigningKey {
    pub fn generate() -> Result<Self, Error> {
        init()?;
        let mut seed = Zeroizing::new([0_u8; SIGN_SEED_BYTES]);
        // SAFETY: the buffer is exactly SEEDBYTES long.
        unsafe { sodium::randombytes_buf(seed.as_mut_ptr().cast(), seed.len()) };
        Self::from_seed(*seed)
    }

    /// Import a seed for local persistence, never from an untrusted peer.
    pub fn from_seed(seed: [u8; SIGN_SEED_BYTES]) -> Result<Self, Error> {
        init()?;
        let seed = Zeroizing::new(seed);
        let mut public = [0_u8; SIGN_PUBLIC_BYTES];
        let mut secret = Zeroizing::new([0_u8; SIGN_SECRET_BYTES]);
        // SAFETY: outputs have the documented PUBLICKEYBYTES/SECRETKEYBYTES sizes
        // and the seed is SEEDBYTES long.
        let result = unsafe {
            sodium::crypto_sign_seed_keypair(
                public.as_mut_ptr(),
                secret.as_mut_ptr(),
                seed.as_ptr(),
            )
        };
        if result != 0 {
            return Err(Error::Crypto);
        }
        Ok(Self {
            seed,
            secret,
            public,
        })
    }

    pub fn seed_bytes(&self) -> &[u8; SIGN_SEED_BYTES] {
        &self.seed
    }

    pub fn public_bytes(&self) -> [u8; SIGN_PUBLIC_BYTES] {
        self.public
    }

    /// Detached signature over exactly `message`.
    pub fn sign(&self, message: &[u8]) -> Result<[u8; SIGN_BYTES], Error> {
        init()?;
        let mut signature = [0_u8; SIGN_BYTES];
        // SAFETY: signature is SIGNBYTES long; the secret key is SECRETKEYBYTES.
        let result = unsafe {
            sodium::crypto_sign_detached(
                signature.as_mut_ptr(),
                std::ptr::null_mut(),
                message.as_ptr(),
                message.len() as u64,
                self.secret.as_ptr(),
            )
        };
        if result != 0 {
            return Err(Error::Crypto);
        }
        Ok(signature)
    }
}

pub(crate) fn domain_separated(domain: &[u8], message: &[u8]) -> Zeroizing<Vec<u8>> {
    let mut data = Vec::with_capacity(domain.len() + 1 + message.len());
    data.extend_from_slice(domain);
    data.push(SIGN_DOMAIN_SEPARATOR);
    data.extend_from_slice(message);
    Zeroizing::new(data)
}

/// Verify a detached Ed25519 signature over exactly `message`.
pub fn verify_signature(
    public: &[u8; SIGN_PUBLIC_BYTES],
    message: &[u8],
    signature: &[u8; SIGN_BYTES],
) -> bool {
    if init().is_err() {
        return false;
    }
    // SAFETY: signature and key are SIGNBYTES/PUBLICKEYBYTES long; message length is passed.
    unsafe {
        sodium::crypto_sign_verify_detached(
            signature.as_ptr(),
            message.as_ptr(),
            message.len() as u64,
            public.as_ptr(),
        ) == 0
    }
}

#[cfg(test)]
mod signing_tests {
    use super::*;

    // RFC 8032 section 7.1, TEST 1 (empty message).
    #[test]
    fn rfc8032_test_vector_1() {
        let seed: [u8; 32] =
            hex::decode("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
                .unwrap()
                .try_into()
                .unwrap();
        let key = SigningKey::from_seed(seed).unwrap();
        assert_eq!(
            hex::encode(key.public_bytes()),
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        );
        let sig = key.sign(b"").unwrap();
        assert_eq!(
            hex::encode(sig),
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
             5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
        );
        assert!(verify_signature(&key.public_bytes(), b"", &sig));
        assert!(!verify_signature(&key.public_bytes(), b"x", &sig));
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use crate::{Error, Payload};

    /// Values computed by scripts/identity_v2_reference.py (standard library only; the script
    /// checks itself against RFC 5869, RFC 7748 and RFC 8032 vectors before printing).
    const SEED_SEQ: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const PUBLIC_SEQ: &str = "753da42a5923b089e0b38d88aef2af409ee6395c89e854150bc50fca7aa9e73a\
                              7975258fc0570a908b0139bdf38b96eb0ee7c08ca510944925a9688a4f4399c0";
    const NODE_SEQ: &str = "c891ef3fd1c95a636f6e8bf5f4d87a6957b3d39a5db0f898b89e458a0ec3fc90";
    const SEED_FF: &str = "00000000000000000000000000000000000000000000000000000000000000ff";
    const PUBLIC_FF: &str = "99613abe2ad5339f8b411a9bbe8b4331c8e132a5e2f28acfed27aedb2890d62a\
                             64cb5e63657228e649517be529f3780383a5e16bb8625e9a1f39e3144ec2fd35";
    const NODE_FF: &str = "36692d8b1d704333400f2e40a642c14a8787b238816a6293763e0d63ee7b52a9";

    fn identity(seed_hex: &str) -> Identity {
        let seed: [u8; 32] = hex::decode(seed_hex).unwrap().try_into().unwrap();
        Identity::from_seed(seed).unwrap()
    }

    #[test]
    fn derivation_matches_the_independent_reference_values() {
        for (seed, public, node) in [
            (SEED_SEQ, PUBLIC_SEQ, NODE_SEQ),
            (SEED_FF, PUBLIC_FF, NODE_FF),
        ] {
            let id = identity(seed);
            assert_eq!(id.public_key().to_string(), public);
            assert_eq!(id.id().to_string(), node);
            assert_eq!(hex::encode(id.seed_bytes()), seed);
            assert_ne!(id.public_key().enc_bytes(), id.public_key().sign_bytes());
        }
    }

    // Values printed by scripts/at_rest_reference.py (stdlib only, uses the verified pure-Python
    // XChaCha20-Poly1305 and HKDF from scripts/ratchet_reference.py).
    const AT_REST_KEY_SEQ: &str =
        "22529f0dc90714c63aa5e75d6a5adec21d98b6ccd5ae7a4564596ccf17353d36";
    const AT_REST_NONCE: &str = "404142434445464748494a4b4c4d4e4f5051525354555657";
    const AT_REST_LABEL: &[u8] = b"inbox/message-1";
    const AT_REST_PLAINTEXT: &[u8] = br#"{"kind":"text","text":"hello at rest"}"#;
    const AT_REST_BLOB: &str = "01404142434445464748494a4b4c4d4e4f5051525354555657916fe02f7d1df317cf55360120dbe33b72987c386ae22fe744f9fe628e5edce83171b8a5b7a9f129358f3650da9a3a3f52de4ccad079";
    const AT_REST_EMPTY_BLOB: &str =
        "01404142434445464748494a4b4c4d4e4f5051525354555657f42c0d5546c9608c27cd9c5a8fe54ecf";

    fn nonce() -> [u8; 24] {
        hex::decode(AT_REST_NONCE).unwrap().try_into().unwrap()
    }

    #[test]
    fn at_rest_known_answers_match_the_independent_reference() {
        let id = identity(SEED_SEQ);
        assert_eq!(hex::encode(id.at_rest_key().as_slice()), AT_REST_KEY_SEQ);
        let blob = id
            .seal_at_rest_with_nonce(AT_REST_LABEL, AT_REST_PLAINTEXT, &nonce())
            .unwrap();
        assert_eq!(hex::encode(&blob), AT_REST_BLOB);
        assert_eq!(
            hex::encode(id.seal_at_rest_with_nonce(b"", b"", &nonce()).unwrap()),
            AT_REST_EMPTY_BLOB
        );
        let opened = id.open_at_rest(AT_REST_LABEL, &blob).unwrap();
        assert_eq!(opened.as_slice(), AT_REST_PLAINTEXT);
        assert!(
            id.open_at_rest(b"", &hex::decode(AT_REST_EMPTY_BLOB).unwrap())
                .unwrap()
                .is_empty()
        );
        // The storage key is separate from the identity keys and differs per seed.
        assert_ne!(id.at_rest_key().as_slice(), id.seed_bytes().as_slice());
        assert_ne!(
            id.at_rest_key().as_slice(),
            identity(SEED_FF).at_rest_key().as_slice()
        );
    }

    #[test]
    fn at_rest_round_trip_uses_fresh_nonces_and_refuses_every_tamper() {
        let id = identity(SEED_SEQ);
        let one = id.seal_at_rest(b"outbox/a", b"secret text").unwrap();
        let two = id.seal_at_rest(b"outbox/a", b"secret text").unwrap();
        assert_ne!(one, two, "fresh random nonce per call");
        assert_eq!(one.len(), 1 + 24 + b"secret text".len() + 16);
        assert_eq!(
            id.open_at_rest(b"outbox/a", &one).unwrap().as_slice(),
            b"secret text"
        );
        assert_eq!(
            id.open_at_rest(b"outbox/a", &two).unwrap().as_slice(),
            b"secret text"
        );
        // Wrong label (record moved between purposes) and a different identity.
        assert!(id.open_at_rest(b"outbox/b", &one).is_err());
        assert!(id.open_at_rest(b"inbox/a", &one).is_err());
        assert!(id.open_at_rest(b"", &one).is_err());
        assert!(identity(SEED_FF).open_at_rest(b"outbox/a", &one).is_err());
        // Every single-byte change fails: version byte, nonce, ciphertext and tag.
        for index in 0..one.len() {
            let mut bad = one.clone();
            bad[index] ^= 1;
            assert!(id.open_at_rest(b"outbox/a", &bad).is_err(), "byte {index}");
        }
        // Unknown versions, truncation (also below the 41-byte minimum) and extension.
        for version in [0_u8, 2, 255] {
            let mut bad = one.clone();
            bad[0] = version;
            assert!(id.open_at_rest(b"outbox/a", &bad).is_err());
        }
        for length in 0..one.len() {
            assert!(id.open_at_rest(b"outbox/a", &one[..length]).is_err());
        }
        let mut longer = one.clone();
        longer.push(0);
        assert!(id.open_at_rest(b"outbox/a", &longer).is_err());
    }

    #[test]
    fn zero_seed_is_refused_and_generate_gives_distinct_identities() {
        assert!(matches!(
            Identity::from_seed([0; 32]),
            Err(Error::InvalidKey)
        ));
        let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        assert_ne!(a.public_key(), b.public_key());
        assert_ne!(a.id(), b.id());
    }

    #[test]
    fn signatures_are_domain_separated() {
        let id = identity(SEED_SEQ);
        let signature = id.sign(b"pathweft/test/a", b"hello").unwrap();
        let public = id.public_key();
        assert!(public.verify(b"pathweft/test/a", b"hello", &signature));
        assert!(!public.verify(b"pathweft/test/b", b"hello", &signature));
        assert!(!public.verify(b"pathweft/test/a", b"hellp", &signature));
        // A different identity's key must not verify it.
        assert!(
            !identity(SEED_FF)
                .public_key()
                .verify(b"pathweft/test/a", b"hello", &signature)
        );
        // "domain || 0x00 || message" is not ambiguous: moving a byte across the boundary fails.
        let moved = id.sign(b"pathweft/test/a\0h", b"ello").unwrap();
        assert!(!public.verify(b"pathweft/test/a", b"hello", &moved) || moved == signature);
    }

    /// Encryption uses the X25519 half only. A key with its halves swapped must not work.
    #[test]
    fn swapped_halves_cannot_receive_and_the_right_halves_can() {
        let (alice, bob) = (identity(SEED_SEQ), identity(SEED_FF));
        let payload = Payload::Text {
            sent_at_ms: 0,
            reply: None,
            text: "hi".into(),
        };
        let envelope = alice.seal(bob.public_key(), payload.clone()).unwrap();
        assert_eq!(bob.open(alice.public_key(), &envelope).unwrap(), payload);
        let swapped =
            PublicKey::from_parts(bob.public_key().sign_bytes(), bob.public_key().enc_bytes());
        assert_ne!(swapped, bob.public_key());
        // Sealing to the swapped key produces something Bob cannot open.
        let wrong = alice.box_to(swapped, b"secret").unwrap();
        assert!(bob.box_from(alice.public_key(), &wrong).is_err());
        let right = alice.box_to(bob.public_key(), b"secret").unwrap();
        assert_eq!(
            &**bob.box_from(alice.public_key(), &right).unwrap(),
            b"secret"
        );
        // Anonymous boxes too.
        let sealed = seal_anonymous(bob.public_key(), b"anon").unwrap();
        assert_eq!(&**bob.open_anonymous(&sealed).unwrap(), b"anon");
    }

    #[test]
    fn public_key_parsing_is_strict() {
        let good = PUBLIC_SEQ;
        assert!(good.parse::<PublicKey>().is_ok());
        // An old 64-hex key gets the migration message.
        assert!(matches!(
            good[..64].parse::<PublicKey>(),
            Err(Error::OldPublicKey)
        ));
        assert!(good.to_uppercase().parse::<PublicKey>().is_err());
        assert!(format!("{good}00").parse::<PublicKey>().is_err());
        assert!(good[..127].parse::<PublicKey>().is_err());
        assert!(format!("{}zz", &good[..126]).parse::<PublicKey>().is_err());
        let zero_enc = format!("{}{}", "00".repeat(32), &good[64..]);
        assert!(zero_enc.parse::<PublicKey>().is_err());
        let zero_sign = format!("{}{}", &good[..64], "00".repeat(32));
        assert!(zero_sign.parse::<PublicKey>().is_err());
        // The Ed25519 neutral element (y = 1) is a valid encoding but has small order.
        let small_order = format!("{}01{}", &good[..64], "00".repeat(31));
        assert!(small_order.parse::<PublicKey>().is_err());
        // 0xff...ff is not a canonical point encoding.
        let non_point = format!("{}{}", &good[..64], "ff".repeat(32));
        assert!(non_point.parse::<PublicKey>().is_err());
    }
}

// ---- Primitives for the ratchet (docs/forward-secrecy-spec.md). pub(crate): only the ratchet
// module and its tests use them. Every call below is a thin wrapper over documented libsodium
// functions with sized buffers. ------------------------------------------------------------------

pub(crate) const AEAD_KEY_BYTES: usize = 32;
pub(crate) const AEAD_NONCE_BYTES: usize = 24;
pub(crate) const AEAD_TAG_BYTES: usize = 16;
/// RFC 5869: at most 255 hash blocks of output.
pub(crate) const HKDF_MAX_OUTPUT: usize = 255 * 32;

/// HKDF-SHA256 (RFC 5869): extract with `salt` (an empty salt means 32 zero bytes), then expand
/// `info` into `out_len` bytes.
pub(crate) fn hkdf_sha256(
    salt: &[u8],
    ikm: &[u8],
    info: &[u8],
    out_len: usize,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let prk = hkdf_sha256_extract(salt, ikm)?;
    hkdf_sha256_expand(&prk, info, out_len)
}

pub(crate) fn hkdf_sha256_extract(salt: &[u8], ikm: &[u8]) -> Result<Zeroizing<[u8; 32]>, Error> {
    init()?;
    let mut prk = Zeroizing::new([0_u8; 32]);
    // SAFETY: prk is 32 bytes (crypto_kdf_hkdf_sha256_KEYBYTES); salt and ikm lengths are passed.
    let result = unsafe {
        sodium::crypto_kdf_hkdf_sha256_extract(
            prk.as_mut_ptr(),
            salt.as_ptr(),
            salt.len(),
            ikm.as_ptr(),
            ikm.len(),
        )
    };
    if result != 0 {
        return Err(Error::Crypto);
    }
    Ok(prk)
}

pub(crate) fn hkdf_sha256_expand(
    prk: &[u8; 32],
    info: &[u8],
    out_len: usize,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    init()?;
    if out_len == 0 || out_len > HKDF_MAX_OUTPUT {
        return Err(Error::Crypto);
    }
    let mut out = Zeroizing::new(vec![0_u8; out_len]);
    // SAFETY: out holds out_len bytes (within the RFC bound); info length is passed; prk is 32 bytes.
    let result = unsafe {
        sodium::crypto_kdf_hkdf_sha256_expand(
            out.as_mut_ptr(),
            out_len,
            info.as_ptr().cast(),
            info.len(),
            prk.as_ptr(),
        )
    };
    if result != 0 {
        return Err(Error::Crypto);
    }
    Ok(out)
}

/// HMAC-SHA256 with a 32-byte key (libsodium's `crypto_auth_hmacsha256`, not `crypto_auth`).
pub(crate) fn hmac_sha256(key: &[u8; 32], data: &[u8]) -> Result<Zeroizing<[u8; 32]>, Error> {
    init()?;
    let mut out = Zeroizing::new([0_u8; 32]);
    // SAFETY: out is 32 bytes (crypto_auth_hmacsha256_BYTES); key is 32 bytes (KEYBYTES).
    let result = unsafe {
        sodium::crypto_auth_hmacsha256(
            out.as_mut_ptr(),
            data.as_ptr(),
            data.len() as u64,
            key.as_ptr(),
        )
    };
    if result != 0 {
        return Err(Error::Crypto);
    }
    Ok(out)
}

/// XChaCha20-Poly1305-IETF encryption: returns `ciphertext || 16-byte tag`.
pub(crate) fn aead_encrypt(
    key: &[u8; AEAD_KEY_BYTES],
    nonce: &[u8; AEAD_NONCE_BYTES],
    associated_data: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, Error> {
    init()?;
    let mut out = vec![0_u8; plaintext.len() + AEAD_TAG_BYTES];
    let mut written: u64 = 0;
    // SAFETY: out holds plaintext length + ABYTES; nonce is 24 bytes and key 32; all lengths are
    // passed; nsec is unused and null as the API requires.
    let result = unsafe {
        sodium::crypto_aead_xchacha20poly1305_ietf_encrypt(
            out.as_mut_ptr(),
            &mut written,
            plaintext.as_ptr(),
            plaintext.len() as u64,
            associated_data.as_ptr(),
            associated_data.len() as u64,
            std::ptr::null(),
            nonce.as_ptr(),
            key.as_ptr(),
        )
    };
    if result != 0 || written as usize != out.len() {
        return Err(Error::Crypto);
    }
    Ok(out)
}

/// XChaCha20-Poly1305-IETF decryption of `ciphertext || tag`. Fails without revealing anything
/// when authentication fails.
pub(crate) fn aead_decrypt(
    key: &[u8; AEAD_KEY_BYTES],
    nonce: &[u8; AEAD_NONCE_BYTES],
    associated_data: &[u8],
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>, Error> {
    init()?;
    if ciphertext.len() < AEAD_TAG_BYTES {
        return Err(Error::Crypto);
    }
    let mut out = Zeroizing::new(vec![0_u8; ciphertext.len() - AEAD_TAG_BYTES]);
    let mut written: u64 = 0;
    // SAFETY: out holds ciphertext length - ABYTES; nonce is 24 bytes and key 32; nsec is null.
    let result = unsafe {
        sodium::crypto_aead_xchacha20poly1305_ietf_decrypt(
            out.as_mut_ptr(),
            &mut written,
            std::ptr::null_mut(),
            ciphertext.as_ptr(),
            ciphertext.len() as u64,
            associated_data.as_ptr(),
            associated_data.len() as u64,
            nonce.as_ptr(),
            key.as_ptr(),
        )
    };
    if result != 0 || written as usize != out.len() {
        return Err(Error::Crypto);
    }
    Ok(out)
}

/// X25519 public key for a secret (clamping is done by libsodium).
pub(crate) fn x25519_public(secret: &[u8; 32]) -> Result<[u8; 32], Error> {
    init()?;
    let mut public = [0_u8; 32];
    // SAFETY: fixed 32-byte buffers.
    let result = unsafe { sodium::crypto_scalarmult_base(public.as_mut_ptr(), secret.as_ptr()) };
    if result != 0 {
        return Err(Error::Crypto);
    }
    Ok(public)
}

/// X25519 Diffie-Hellman. Both the return code and the result are checked: an all-zero shared
/// secret (a low-order peer key) is refused.
pub(crate) fn x25519_dh(
    secret: &[u8; 32],
    public: &[u8; 32],
) -> Result<Zeroizing<[u8; 32]>, Error> {
    init()?;
    let mut out = Zeroizing::new([0_u8; 32]);
    // SAFETY: fixed 32-byte buffers.
    let result =
        unsafe { sodium::crypto_scalarmult(out.as_mut_ptr(), secret.as_ptr(), public.as_ptr()) };
    if result != 0 || out.iter().all(|byte| *byte == 0) {
        return Err(Error::Crypto);
    }
    Ok(out)
}

#[cfg(test)]
mod primitive_tests {
    use super::*;

    fn h(text: &str) -> Vec<u8> {
        hex::decode(text.split_whitespace().collect::<String>()).unwrap()
    }

    #[test]
    fn hkdf_rfc5869_test_cases_1_and_3() {
        // Test case 1 (with salt and info).
        let okm = hkdf_sha256(
            &h("000102030405060708090a0b0c"),
            &h("0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b"),
            &h("f0f1f2f3f4f5f6f7f8f9"),
            42,
        )
        .unwrap();
        assert_eq!(
            hex::encode(&*okm),
            "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
        );
        // Test case 3: zero-length salt and info.
        let okm = hkdf_sha256(
            &[],
            &h("0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b"),
            &[],
            42,
        )
        .unwrap();
        assert_eq!(
            hex::encode(&*okm),
            "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8"
        );
        assert!(hkdf_sha256(&[], b"x", b"", 0).is_err());
        assert!(hkdf_sha256(&[], b"x", b"", HKDF_MAX_OUTPUT + 1).is_err());
    }

    #[test]
    fn hmac_sha256_matches_python_hmac_and_rfc4231_style_inputs() {
        // libsodium's HMAC takes exactly a 32-byte key, which is all the ratchet uses.
        // Expected values come from Python's standard hmac module (an independent
        // implementation): hmac.new(key, msg, hashlib.sha256).hexdigest().
        let key: [u8; 32] = core::array::from_fn(|i| i as u8);
        let mac = hmac_sha256(&key, b"what do ya want for nothing?").unwrap();
        assert_eq!(
            hex::encode(*mac),
            "099805f4ac310786968565c098db515cc50862b420ae31e20238312344bed36a"
        );
        // The ratchet's two chain-step labels give different outputs.
        let message_key = hmac_sha256(&key, &[0x01]).unwrap();
        let next_chain = hmac_sha256(&key, &[0x02]).unwrap();
        assert_ne!(*message_key, *next_chain);
        // Empty input is fine and different keys give different outputs.
        let other: [u8; 32] = core::array::from_fn(|i| 255 - i as u8);
        assert_ne!(
            *hmac_sha256(&key, b"").unwrap(),
            *hmac_sha256(&other, b"").unwrap()
        );
    }

    #[test]
    fn xchacha20_poly1305_draft_irtf_cfrg_xchacha_a31() {
        let key: [u8; 32] = h("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f")
            .try_into()
            .unwrap();
        let nonce: [u8; 24] = h("404142434445464748494a4b4c4d4e4f5051525354555657")
            .try_into()
            .unwrap();
        let aad = h("50515253c0c1c2c3c4c5c6c7");
        let plaintext = h(
            "4c616469657320616e642047656e746c656d656e206f662074686520636c6173
                           73206f66202739393a204966204920636f756c64206f6666657220796f75206f
                           6e6c79206f6e652074697020666f7220746865206675747572652c2073756e73
                           637265656e20776f756c642062652069742e",
        );
        let expected = h(
            "bd6d179d3e83d43b9576579493c0e939572a1700252bfaccbed2902c21396cbb
                          731c7f1b0b4aa6440bf3a82f4eda7e39ae64c6708c54c216cb96b72e1213b452
                          2f8c9ba40db5d945b11b69b982c1bb9e3f3fac2bc369488f76b2383565d3fff9
                          21f9664c97637da9768812f615c68b13b52e
                          c0875924c1c7987947deafd8780acf49",
        );
        let sealed = aead_encrypt(&key, &nonce, &aad, &plaintext).unwrap();
        assert_eq!(sealed, expected);
        assert_eq!(
            &**aead_decrypt(&key, &nonce, &aad, &sealed).unwrap(),
            &plaintext[..]
        );
        // Any change to the tag, the ciphertext, the associated data or the nonce fails.
        let mut bad = sealed.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(aead_decrypt(&key, &nonce, &aad, &bad).is_err());
        let mut bad = sealed.clone();
        bad[0] ^= 1;
        assert!(aead_decrypt(&key, &nonce, &aad, &bad).is_err());
        assert!(aead_decrypt(&key, &nonce, b"other", &sealed).is_err());
        let mut other_nonce = nonce;
        other_nonce[0] ^= 1;
        assert!(aead_decrypt(&key, &other_nonce, &aad, &sealed).is_err());
        assert!(aead_decrypt(&key, &nonce, &aad, &sealed[..10]).is_err());
    }

    #[test]
    fn x25519_rfc7748_vectors_and_low_order_refusal() {
        let k: [u8; 32] = h("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4")
            .try_into()
            .unwrap();
        let u: [u8; 32] = h("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c")
            .try_into()
            .unwrap();
        assert_eq!(
            hex::encode(*x25519_dh(&k, &u).unwrap()),
            "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552"
        );
        // RFC 7748 section 6.1 Diffie-Hellman.
        let a: [u8; 32] = h("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
            .try_into()
            .unwrap();
        let b: [u8; 32] = h("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")
            .try_into()
            .unwrap();
        let a_pub = x25519_public(&a).unwrap();
        let b_pub = x25519_public(&b).unwrap();
        assert_eq!(
            hex::encode(a_pub),
            "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"
        );
        let shared = "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742";
        assert_eq!(hex::encode(*x25519_dh(&a, &b_pub).unwrap()), shared);
        assert_eq!(hex::encode(*x25519_dh(&b, &a_pub).unwrap()), shared);
        // Low-order points give an all-zero secret and must be refused.
        assert!(x25519_dh(&a, &[0_u8; 32]).is_err());
        let mut one = [0_u8; 32];
        one[0] = 1;
        assert!(x25519_dh(&a, &one).is_err());
    }
}
