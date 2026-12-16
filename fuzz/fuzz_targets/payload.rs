//! What an envelope holds once decrypted: the payload JSON, a `Secure` payload's header and
//! ciphertext, a ratchet header on its own, and the inner message of a ratchet message.
#![no_main]

use libfuzzer_sys::fuzz_target;
use pathweft_core::ratchet::Header;
use pathweft_core::{Inner, Payload, check_inner_id};

fuzz_target!(|data: &[u8]| {
    if let Ok(payload) = serde_json::from_slice::<Payload>(data) {
        let _ = payload.validate();
        let _ = payload.decode_secure();
    }
    if let Ok(header) = Header::from_bytes(data) {
        // A header that parses must write back to the same bytes.
        assert_eq!(header.to_bytes(), data);
    }
    if let Ok(inner) = Inner::from_bytes(data) {
        let _ = inner.validate();
        let _ = check_inner_id(&inner);
        let _ = inner.into_payload();
    }
});
