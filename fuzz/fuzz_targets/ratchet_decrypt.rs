//! A forged or garbled ratchet message against a real established session: any header the parser
//! accepts and any ciphertext. Decrypt must refuse without panicking and never mutate the session.
#![no_main]

use libfuzzer_sys::fuzz_target;
use pathweft_core::Identity;
use pathweft_core::ratchet::{Header, Session, accept_first_flight_for, start_session};
use std::sync::OnceLock;

fn bob() -> &'static Session {
    static BOB: OnceLock<Session> = OnceLock::new();
    BOB.get_or_init(|| {
        let alice_id = Identity::from_seed([1; 32]).unwrap();
        let bob_id = Identity::from_seed([2; 32]).unwrap();
        let alice =
            start_session(&alice_id, bob_id.public_key(), None, [0x21; 32], [0x22; 32]).unwrap();
        let (_, header, ciphertext) = alice.encrypt(b"first").unwrap();
        accept_first_flight_for(
            &bob_id,
            alice_id.public_key(),
            None,
            &header,
            &ciphertext,
            [0x23; 32],
        )
        .unwrap()
        .0
    })
}

fuzz_target!(|data: &[u8]| {
    let Some((&split, rest)) = data.split_first() else {
        return;
    };
    let split = (split as usize).min(rest.len());
    let (header, ciphertext) = rest.split_at(split);
    if let Ok(header) = Header::from_bytes(header) {
        let session = bob();
        let before = session.to_json();
        let _ = session.decrypt(&header, ciphertext, [0x24; 32]);
        assert_eq!(
            *session.to_json(),
            *before,
            "decrypt changed the session it was called on"
        );
    }
});
