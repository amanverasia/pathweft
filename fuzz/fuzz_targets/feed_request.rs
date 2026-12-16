//! A feed request from a neighbour (push, list, get) to a node that follows one feed. The handler is the node's own, reached through `pathweft_node::fuzz_api` (compiled only
//! under `cfg(fuzzing)`).
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    pathweft_node::fuzz_api::feed_request(data);
});
