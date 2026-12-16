//! Protected Links from the network: a responder's `Msg 1` and `Msg 3`, an initiator's `Msg 2`,
//! and records on an established link.
#![no_main]

use libfuzzer_sys::fuzz_target;
use pathweft_core::Identity;
use pathweft_core::link::{
    InitiatorHandshake, LinkAuthConfig, LinkSession, MSG1_BYTES, MSG2_BYTES, MSG3_BYTES,
    ResponderHandshake,
};
use std::sync::OnceLock;

fn relay() -> &'static Identity {
    static RELAY: OnceLock<Identity> = OnceLock::new();
    RELAY.get_or_init(|| Identity::from_seed([3; 32]).unwrap())
}

/// A fresh established pair (initiator, responder).
fn established() -> (LinkSession, LinkSession) {
    let (initiator, msg1) =
        InitiatorHandshake::start(LinkAuthConfig::anonymous(None), [5; 32]).unwrap();
    let (responder, msg2) =
        ResponderHandshake::accept(LinkAuthConfig::public_relay(relay(), None), &msg1, [6; 32])
            .unwrap();
    let (initiator, msg3, _) = initiator.finish(&msg2).unwrap();
    let (responder, _) = responder.finish(&msg3).unwrap();
    (initiator, responder)
}

fuzz_target!(|data: &[u8]| {
    if let Some(msg1) = data.get(..MSG1_BYTES) {
        let msg1: &[u8; MSG1_BYTES] = msg1.try_into().unwrap();
        for config in [
            LinkAuthConfig::anonymous(None),
            LinkAuthConfig::public_relay(relay(), None),
        ] {
            if let Ok((pending, _)) = ResponderHandshake::accept(config, msg1, [7; 32])
                && let Some(msg3) = data.get(MSG1_BYTES..MSG1_BYTES + MSG3_BYTES)
            {
                let _ = pending.finish(msg3.try_into().unwrap());
            }
        }
    }
    if let Some(msg2) = data.get(..MSG2_BYTES) {
        let (initiator, _) =
            InitiatorHandshake::start(LinkAuthConfig::anonymous(None), [8; 32]).unwrap();
        let _ = initiator.finish(msg2.try_into().unwrap());
    }
    let (mut initiator, mut responder) = established();
    let _ = responder.open_wire_record(data);
    let _ = initiator.open_record(data);
    // The same bytes as a stream of records, each with its 2-byte length header.
    let mut rest = data;
    while rest.len() >= 2 {
        let len = u16::from_be_bytes([rest[0], rest[1]]) as usize;
        let Some(record) = rest.get(..2 + len) else {
            break;
        };
        let _ = responder.open_wire_record(record);
        rest = &rest[2 + len..];
    }
});
