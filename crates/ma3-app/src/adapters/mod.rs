//! External service implementations injected by the binary.

pub mod embedding;
pub mod fake_payment;
pub mod log_mailer;
pub mod oidc;
pub mod paddle;
pub mod resend;

pub use embedding::{DashScopeEmbedder, FakeEmbedder, QUERY_INSTRUCTION};
pub use fake_payment::{FakeCall, FakePaymentProvider};
pub use log_mailer::LogMailer;
pub use oidc::OidcProvider;
pub use paddle::{PaddleOptions, PaddleProvider, verify_signature};
pub use resend::ResendMailer;
