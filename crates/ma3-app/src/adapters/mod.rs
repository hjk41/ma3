//! External service implementations injected by the binary.

pub mod embedding;

pub use embedding::{DashScopeEmbedder, FakeEmbedder, QUERY_INSTRUCTION};
