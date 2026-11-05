//! Knowledge use cases: search, get, write, attest, manage and usage.
//!
//! Services are the only place business rules live; MCP and web handlers are
//! thin adapters over these functions.

mod attest;
mod common;
pub mod export;
mod get;
pub mod jobs;
mod manage;
mod permissions;
mod search;
mod types;
mod usage;
mod write;

pub use attest::attest;
pub use get::{anonymous_visible, get, hidden_reason};
pub use manage::manage;
pub use permissions::{RecordPermissions, permissions};
pub use search::{search, search_with_options};
pub use types::*;
pub use usage::usage;
pub use write::write;
