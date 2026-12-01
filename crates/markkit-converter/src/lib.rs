//! Optional Rust conversion service. Parsing remains in Markkit; durable jobs,
//! artifact ownership and authenticated HTTP belong to this executable's crate.
//! Model inference is an external, deployment-owned endpoint.

pub mod api;
pub mod artifacts;
pub mod config;
pub mod database;
pub mod helper;
pub mod inference;
pub mod worker;

use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_INPUT: usize = 8 * 1024 * 1024;
pub const MAX_OUTPUT: usize = 32 * 1024 * 1024;
pub const MAX_PAGES: usize = 200;
pub const MAX_PIXELS: u64 = 24_000_000;
pub const LEASE_SECONDS: f64 = 180.;

/// Stable public failure code. Third-party errors, parser output, credentials
/// and source document text must never become persisted job diagnostics.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct Failure(pub &'static str);

pub type Result<T> = std::result::Result<T, Failure>;

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
