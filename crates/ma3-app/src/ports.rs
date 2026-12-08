//! Traits for external services (Embedder, PaymentProvider, Mailer,
//! IdentityProvider, Clock).
//!
//! No implementations live here yet: concrete adapters are injected by the
//! binary (architecture §2.2). The value types below are local placeholders so
//! the contracts can be compiled before `ma3-core` grows the corresponding
//! domain types.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use http::HeaderMap;
use url::Url;

/// Result alias for port operations.
pub type PortResult<T> = anyhow::Result<T>;

// ── Embeddings ──────────────────────────────────────────────────────────────

/// Text embedding provider (e.g. DashScope).
#[async_trait]
pub trait Embedder: Send + Sync {
    /// Model identifier, e.g. `qwen3.7-text-embedding-flash`.
    fn model(&self) -> &str;

    /// Vector dimensions; must match the `vector(n)` column.
    fn dimensions(&self) -> usize;

    /// Embed a search query, applying the provider's query prefix.
    async fn embed_query(&self, query: &str) -> PortResult<Vec<f32>>;

    /// Embed documents for storage.
    async fn embed_documents(&self, documents: &[String]) -> PortResult<Vec<Vec<f32>>>;
}

// ── Billing ─────────────────────────────────────────────────────────────────

pub use ma3_core::model::Plan;
pub use ma3_core::plans::{Currency, Interval};

/// Placeholder for the core organization model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Org {
    pub id: String,
    pub name: String,
}

/// Kind of one-time payment order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentOrderKind {
    PrepaidTerm,
    SeatTopup,
}

impl PaymentOrderKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrepaidTerm => "prepaid_term",
            Self::SeatTopup => "seat_topup",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "prepaid_term" => Some(Self::PrepaidTerm),
            "seat_topup" => Some(Self::SeatTopup),
            _ => None,
        }
    }
}

/// A local one-time payment order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentOrder {
    pub id: String,
    pub org_id: String,
    pub kind: PaymentOrderKind,
    pub seats: u32,
    pub interval: Option<Interval>,
    pub amount_minor: u64,
    pub currency: Currency,
    /// Catalog price id for prepaid terms; `None` for custom seat top-ups.
    pub provider_price_id: Option<String>,
    /// Custom-item description for seat top-ups.
    pub description: Option<String>,
}

/// Result of creating a hosted checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutSession {
    /// Paddle transaction id (`txn_…`); the browser opens it with Paddle.js.
    pub transaction_id: String,
    /// Hosted URL when the provider uses redirects instead of an overlay.
    pub url: Option<Url>,
}

/// A local subscription projection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    pub org_id: String,
    pub provider_subscription_id: Option<String>,
    pub provider_customer_id: Option<String>,
    pub interval: Option<Interval>,
    pub currency: Option<Currency>,
    pub seats: u32,
    pub status: String,
    pub current_period_end: Option<DateTime<Utc>>,
    pub cancel_at_period_end: bool,
}

/// Remote subscription snapshot returned by the provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSubscription {
    pub id: String,
    pub status: String,
    pub seats: u32,
    pub current_period_end: Option<DateTime<Utc>>,
    pub cancel_at_period_end: bool,
    pub customer_id: Option<String>,
    pub currency: Option<Currency>,
    pub interval: Option<Interval>,
    pub price_id: Option<String>,
    pub org_id: Option<String>,
}

/// Remote transaction snapshot returned by the provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTransaction {
    pub id: String,
    pub status: String,
    pub amount_minor: i64,
    pub currency: Option<Currency>,
    pub subscription_id: Option<String>,
    pub customer_id: Option<String>,
    pub org_id: Option<String>,
    pub kind: Option<String>,
    pub order_id: Option<String>,
    /// Total quantity across the transaction's items, as actually paid. The
    /// buyer can change it in Paddle's checkout, so it may differ from ours.
    pub quantity: Option<u32>,
    /// Paddle `origin` (`web`, `api`, `subscription_recurring`, `subscription_update`, …).
    pub origin: Option<String>,
}

/// A verified webhook event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookEvent {
    pub id: String,
    pub event_type: String,
    pub payload: serde_json::Value,
}

/// Payments/subscription provider (architecture §9.2).
#[async_trait]
pub trait PaymentProvider: Send + Sync {
    /// Paddle.js client-side token (safe to render in the page).
    fn client_token(&self) -> &str {
        ""
    }

    /// Paddle.js environment (`sandbox` / `production`).
    fn environment(&self) -> &str {
        "sandbox"
    }

    async fn create_subscription_checkout(
        &self,
        org: &Org,
        plan: Plan,
        interval: Interval,
        seats: u32,
        currency: Currency,
    ) -> PortResult<CheckoutSession>;

    async fn create_one_time_checkout(
        &self,
        org: &Org,
        order: &PaymentOrder,
    ) -> PortResult<CheckoutSession>;

    async fn customer_portal_url(&self, sub: &Subscription) -> PortResult<Url>;

    /// Change seats, prorated by the provider.
    async fn update_seats(&self, sub: &Subscription, seats: u32) -> PortResult<()>;

    async fn fetch_subscription(
        &self,
        provider_subscription_id: &str,
    ) -> PortResult<RemoteSubscription>;

    async fn fetch_transaction(&self, provider_txn_id: &str) -> PortResult<RemoteTransaction>;

    fn verify_webhook(&self, headers: &HeaderMap, body: &[u8]) -> PortResult<WebhookEvent>;
}

// ── Mail ────────────────────────────────────────────────────────────────────

/// An outbound transactional email.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Email {
    pub to: Vec<String>,
    pub subject: String,
    pub text: String,
    pub html: Option<String>,
}

/// Why an email could not be delivered.
#[derive(Debug, thiserror::Error)]
pub enum MailError {
    /// The provider rejected the message; retrying cannot help.
    #[error("mail delivery failed: {0}")]
    Permanent(String),
    /// A transient failure (429, 5xx, network); the job should retry.
    #[error("mail delivery failed (retryable): {0}")]
    Retryable(String),
}

impl MailError {
    /// Whether the caller should retry later.
    pub fn retryable(&self) -> bool {
        matches!(self, Self::Retryable(_))
    }
}

/// Transactional mail provider.
#[async_trait]
pub trait Mailer: Send + Sync {
    async fn send(&self, msg: Email) -> PortResult<()>;

    /// Whether this mailer can actually deliver mail. The logging adapter
    /// reports `false`; optional notifications then skip silently.
    fn is_configured(&self) -> bool {
        true
    }
}

// ── Identity ────────────────────────────────────────────────────────────────

/// Externally verified identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalIdentity {
    pub provider: String,
    pub subject: String,
    pub email: Option<String>,
    pub email_verified: bool,
    pub name: Option<String>,
}

/// OIDC identity provider used for browser login.
#[async_trait]
pub trait IdentityProvider: Send + Sync {
    /// Build the authorization-code + PKCE authorize URL.
    async fn authorize_url(
        &self,
        redirect_uri: &str,
        state: &str,
        code_challenge: &str,
    ) -> PortResult<Url>;

    /// Exchange an authorization code for the external identity.
    async fn exchange_code(
        &self,
        code: &str,
        code_verifier: &str,
        redirect_uri: &str,
    ) -> PortResult<ExternalIdentity>;

    /// Build an authorize URL that also binds an OIDC `nonce`.
    ///
    /// The default ignores the nonce so simple providers remain source
    /// compatible.
    async fn authorize_url_with_nonce(
        &self,
        redirect_uri: &str,
        state: &str,
        code_challenge: &str,
        nonce: &str,
    ) -> PortResult<Url> {
        let _ = nonce;
        self.authorize_url(redirect_uri, state, code_challenge)
            .await
    }

    /// Exchange a code and validate the ID-token `nonce` when present.
    async fn exchange_code_with_nonce(
        &self,
        code: &str,
        code_verifier: &str,
        redirect_uri: &str,
        nonce: &str,
    ) -> PortResult<ExternalIdentity> {
        let _ = nonce;
        self.exchange_code(code, code_verifier, redirect_uri).await
    }
}

// ── Clock ───────────────────────────────────────────────────────────────────

/// Injectable clock so use cases and tests do not call `Utc::now()` directly.
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

/// Production clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        // Postgres stores microseconds; Linux clocks have nanoseconds. Truncate so
        // a value read back from the database equals the value that was written.
        chrono::SubsecRound::trunc_subsecs(Utc::now(), 6)
    }
}

/// Deterministic clock for tests.
#[derive(Debug, Clone, Copy)]
pub struct FixedClock {
    now: DateTime<Utc>,
}

impl FixedClock {
    /// Create a clock pinned to `now`.
    pub fn new(now: DateTime<Utc>) -> Self {
        Self {
            now: chrono::SubsecRound::trunc_subsecs(now, 6),
        }
    }
}

impl Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        self.now
    }
}
