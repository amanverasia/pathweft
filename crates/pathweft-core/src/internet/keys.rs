use super::{Invalid, Result, require};
use crate::{NodeId, crypto};
use k256::schnorr::SigningKey;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

pub struct TransportMasterSecret([u8; 32]);
impl Zeroize for TransportMasterSecret {
    fn zeroize(&mut self) {
        self.0.zeroize()
    }
}
impl Drop for TransportMasterSecret {
    fn drop(&mut self) {
        self.zeroize()
    }
}
impl ZeroizeOnDrop for TransportMasterSecret {}
pub enum Purpose {
    Pairwise(NodeId),
    Invite([u8; 32]),
    StaticPilot,
}
pub type Secret = Zeroizing<[u8; 32]>;
pub fn public_key(secret: &[u8; 32]) -> Result<[u8; 32]> {
    Ok(SigningKey::from_bytes(secret)
        .map_err(|_| Invalid)?
        .verifying_key()
        .to_bytes()
        .into())
}
impl TransportMasterSecret {
    pub fn generate() -> Self {
        let mut m = Self([0; 32]);
        crypto::random_fill(&mut m.0);
        m
    }
    pub fn restore(bytes: &[u8; 32]) -> Self {
        Self(*bytes)
    }
    pub fn for_storage(&self) -> &[u8; 32] {
        &self.0
    }
    pub fn derive(
        &self,
        owner: NodeId,
        purpose: Purpose,
        generation: u64,
    ) -> Result<(Secret, [u8; 32])> {
        require(generation > 0)?;
        let (tag, context) = match purpose {
            Purpose::Pairwise(id) => (1, id.0),
            Purpose::Invite(id) => (2, id),
            Purpose::StaticPilot => (3, [0; 32]),
        };
        let mut info = b"pathweft/internet/key/v1\0".to_vec();
        info.push(tag);
        info.extend(owner.0);
        info.extend(context);
        info.extend(generation.to_be_bytes());
        let prk = crypto::hkdf_sha256_extract(&[0; 32], &self.0)?;
        for counter in 0..=u32::MAX {
            info.extend(counter.to_be_bytes());
            let mut key = Zeroizing::new([0; 32]);
            key.copy_from_slice(&crypto::hkdf_sha256_expand(&prk, &info, 32)?);
            if let Ok(pk) = public_key(&key) {
                return Ok((key, pk));
            }
            info.truncate(info.len() - 4);
        }
        Err(Invalid)
    }
}
