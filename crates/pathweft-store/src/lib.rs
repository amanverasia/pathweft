//! Pathweft sealed-photo store library.
//!
//! HTTP interface (decided 31 December 2026, E-134):
//! - `PUT /v1/o/<id>` with `Content-Length` (at most 212 KiB) and `X-Delete-Hash`.
//! - `GET /v1/o/<id>` with zero or one `Range: bytes=a-b`.
//! - `DELETE /v1/o/<id>` with `X-Delete-Token`.
//! - `GET /v1/health`.

pub mod clock;
pub mod config;
pub mod server;
pub mod store;

pub use config::Config;
pub use store::Store;
