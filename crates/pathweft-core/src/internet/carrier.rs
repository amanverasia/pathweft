use super::{Reader, Result, require};
use crate::{Envelope, MAX_CIPHERTEXT_BYTES, NodeId, VERSION};
use uuid::Uuid;

const HEADER: usize = 109;
pub const MAX_SIZE: usize = HEADER + MAX_CIPHERTEXT_BYTES;

pub fn encode_carrier(e: &Envelope) -> Result<Vec<u8>> {
    e.validate()?;
    let mut b = Vec::with_capacity(HEADER + e.ciphertext.len());
    b.extend([1, e.version]);
    b.extend(e.id.as_bytes());
    b.extend(e.source.0);
    b.extend(e.destination.0);
    b.push(e.remaining_hops);
    b.extend(e.nonce);
    b.extend((e.ciphertext.len() as u16).to_be_bytes());
    b.extend(&e.ciphertext);
    Ok(b)
}
pub fn decode_carrier(bytes: &[u8]) -> Result<Envelope> {
    require((HEADER..=MAX_SIZE).contains(&bytes.len()))?;
    let mut r = Reader(bytes);
    require(r.byte()? == 1 && r.byte()? == VERSION)?;
    let id = Uuid::from_bytes(r.array()?);
    let source = NodeId(r.array()?);
    let destination = NodeId(r.array()?);
    let remaining_hops = r.byte()?;
    let nonce = r.array()?;
    let ciphertext = r.sized()?;
    r.end()?;
    let e = Envelope {
        version: VERSION,
        id,
        source,
        destination,
        remaining_hops,
        nonce,
        ciphertext: ciphertext.to_vec(),
    };
    e.validate()?;
    Ok(e)
}
/// Deduplication tuple. Only persist after authenticating the envelope.
pub fn carrier_packet_id(e: &Envelope) -> (Uuid, [u8; 32]) {
    (e.id, e.content_hash())
}
