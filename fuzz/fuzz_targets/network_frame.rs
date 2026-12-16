//! Bytes from a neighbour: `parse_network_frame`, then the envelope checks, or a discovery frame
//! fed to a fresh node and to a node that has already met its neighbour and found routes (so
//! route requests, replies and hops reach the deeper code).
#![no_main]

#[path = "common/discovery_pair.rs"]
mod discovery_pair;

use discovery_pair::{LINK, identities, node, warmed};
use libfuzzer_sys::fuzz_target;
use pathweft_core::discovery::{Input, LinkKind, NetworkFrame, parse_network_frame};

fuzz_target!(|data: &[u8]| {
    match parse_network_frame(data) {
        Ok(NetworkFrame::Legacy(envelope)) => {
            let _ = envelope.validate();
        }
        Ok(NetworkFrame::Discovery(frame)) => {
            let (me, peer) = identities();
            let mut fresh = node(&me, &peer, 1, true);
            let _ = fresh.handle(
                0,
                Input::LinkUp {
                    link: LINK,
                    kind: LinkKind::Lan,
                },
            );
            let _ = fresh.handle(
                1,
                Input::Frame {
                    link: Some(LINK),
                    frame: frame.clone(),
                },
            );
            for relay in [true, false] {
                let (mut warm, _) = warmed(relay);
                let _ = warm.handle(
                    6_000,
                    Input::Frame {
                        link: Some(LINK),
                        frame: frame.clone(),
                    },
                );
                let _ = warm.handle(
                    6_001,
                    Input::Frame {
                        link: None,
                        frame: frame.clone(),
                    },
                );
                let _ = warm.handle(70_000, Input::Tick);
            }
        }
        Err(_) => {}
    }
});
