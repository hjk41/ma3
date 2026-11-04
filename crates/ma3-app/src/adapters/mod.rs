//! External service implementations injected by the binary.

pub mod embedding;
pub mod oidc;

pub use embedding::{DashScopeEmbedder, FakeEmbedder, QUERY_INSTRUCTION};
pub use oidc::OidcProvider;
