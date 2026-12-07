//! Knowledge use cases: search, get, write, attest, manage and usage.
//!
//! Services are the only place business rules live; MCP and web handlers are
//! thin adapters over these functions.

mod attest;
mod common;
pub mod events;
pub mod export;
mod get;
pub mod jobs;
mod manage;
mod permissions;
mod public;
mod search;
mod types;
mod usage;
mod write;

pub use attest::attest;
pub use get::{anonymous_visible, get, get_with_params, hidden_reason};
pub use manage::manage;
pub use permissions::{RecordPermissions, permissions};
pub use public::{
    PublicRecordPage, PublicRecordView, list_public_records, public_record, summary_excerpt,
};
pub(crate) use search::QueryEmbedding;
pub(crate) use search::search_with_embedding;
pub(crate) use search::{identifier_tokens, normalize_tags, selected_spaces};
pub use search::{search, search_with_options, search_with_source};
pub use types::*;
pub use usage::usage;
pub use write::write;
