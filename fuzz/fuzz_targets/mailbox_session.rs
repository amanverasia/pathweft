//! A mailbox relay session: account requests from a client with no account, and deposit, pickup and save messages from the label owner, one per line, against a fresh relay store. The handler is the node's own, reached through `pathweft_node::fuzz_api` (compiled only
//! under `cfg(fuzzing)`).
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    pathweft_node::fuzz_api::mailbox_session(data);
});
