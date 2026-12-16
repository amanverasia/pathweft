//! A datagram on a discovered mailbox circuit. The handler is the node's own, reached through `pathweft_node::fuzz_api` (compiled only
//! under `cfg(fuzzing)`).
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    pathweft_node::fuzz_api::routed_datagram(data);
});
