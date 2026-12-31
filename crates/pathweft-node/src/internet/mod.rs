//! Opt-in relay machinery. No network activity until an approved session is run.
pub mod checkpoint;
pub mod connector;
pub mod core_adapter;
pub mod endpoint;
pub mod journal;
#[cfg(any(test, feature = "test-support"))]
pub mod lab;
pub mod publisher;
pub mod qualify;
pub mod relay_pool;
pub mod relay_session;
pub mod retry;
pub mod service;
#[cfg(test)]
mod tests;
pub mod url_policy;

pub const FRAME: usize = 65536;
pub const HORIZON: u64 = 9 * 86400 + 1800;
pub mod authorized;
pub mod bindings;
pub mod descriptors;
pub mod invites;
pub mod offers;
pub mod photo_store;
pub mod transport_store;
