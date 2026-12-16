//! What a mailbox owner opens after picking up a copy: anyone can seal anything to the owner's mailbox key. The handler is the node's own, reached through `pathweft_node::fuzz_api` (compiled only
//! under `cfg(fuzzing)`).
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    pathweft_node::fuzz_api::mailbox_copy(data);
});
