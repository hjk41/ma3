//! Shared application context passed to services, MCP/web handlers and jobs.
//!
//! This is the M1 integration contract: services take `&AppCtx` plus a
//! `&RequestActor` (see `actor`), never raw pools or config structs from the
//! binary.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use url::Url;

use crate::adapters::LogMailer;
use crate::ports::{Clock, Embedder, IdentityProvider, Mailer, PaymentProvider, SystemClock};

/// A small process-local cache for rendered public artifacts (sitemap shards).
///
/// It is deliberately not shared between processes: entries rebuild after a
/// restart or TTL expiry and correctness never depends on them.
#[derive(Default)]
pub struct MemoryCache {
    entries: Mutex<HashMap<String, CacheEntry>>,
}

struct CacheEntry {
    stored_at: DateTime<Utc>,
    value: String,
}

impl MemoryCache {
    /// Return a cached value when it is younger than `ttl`.
    pub fn get(&self, key: &str, now: DateTime<Utc>, ttl: Duration) -> Option<String> {
        let entries = self.entries.lock().ok()?;
        let entry = entries.get(key)?;
        if now - entry.stored_at < ttl {
            Some(entry.value.clone())
        } else {
            None
        }
    }

    /// Store or replace a value.
    pub fn put(&self, key: String, now: DateTime<Utc>, value: String) {
        if let Ok(mut entries) = self.entries.lock() {
            entries.insert(
                key,
                CacheEntry {
                    stored_at: now,
                    value,
                },
            );
        }
    }
}

/// Deployment mode (decision L0-1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Saas,
    SelfHost,
}

/// Application-level configuration derived from the binary's `Config`.
#[derive(Debug, Clone)]
pub struct AppConfig {
    pub mode: Mode,
    /// Public base URL, e.g. `https://ma3.io` (OAuth resource, canonical URLs).
    pub public_base_url: Url,
    /// 32-byte key for API key ciphertext (AES-256-GCM) and session signing.
    /// `None` only in tests/tools that never touch credentials.
    pub secret_key: Option<[u8; 32]>,
    /// Platform admin user ids (decision L3-7).
    pub admin_user_ids: HashSet<String>,
    /// Commons enabled (self-host default false).
    pub commons_enabled: bool,
    /// Duplicate thresholds (decision L4-6).
    pub dedupe_block: f64,
    pub dedupe_warn: f64,
    /// `MA3_SERVICE_VERSION`, when set (reported by `/healthz` and `ma3_whoami`).
    pub service_version: Option<String>,
    /// `MA3_METRICS_TOKEN`; when set, `/metrics` also accepts this Bearer token.
    pub metrics_token: Option<String>,
    /// Operator identity shown on the legal pages.
    pub legal_operator_name: String,
    /// Contact address shown on the legal and pricing pages.
    pub contact_email: String,
    /// Effective date shown on the legal pages.
    pub legal_effective_date: String,
    /// Whether legal pages show the "draft — pending legal review" banner.
    pub legal_draft: bool,
}

impl AppConfig {
    /// Defaults suitable for tests.
    pub fn for_tests() -> Self {
        Self {
            mode: Mode::Saas,
            public_base_url: Url::parse("http://localhost:8000").expect("static url"),
            secret_key: Some([7u8; 32]),
            admin_user_ids: HashSet::new(),
            commons_enabled: true,
            dedupe_block: 0.85,
            dedupe_warn: 0.80,
            service_version: None,
            metrics_token: None,
            legal_operator_name: "ma3".to_owned(),
            contact_email: "support@ma3.io".to_owned(),
            legal_effective_date: "2026-11-05".to_owned(),
            legal_draft: true,
        }
    }

    pub fn is_platform_admin(&self, user_id: &str) -> bool {
        self.admin_user_ids.contains(user_id)
    }
}

/// Shared context for services, handlers and jobs.
#[derive(Clone)]
pub struct AppCtx {
    pub pool: PgPool,
    pub clock: Arc<dyn Clock>,
    pub config: Arc<AppConfig>,
    /// `None` when no embedding provider is configured (lexical-only search).
    pub embedder: Option<Arc<dyn Embedder>>,
    /// Human login provider (Authing / OIDC). `None` in self-host local-only mode.
    pub idp: Option<Arc<dyn IdentityProvider>>,
    /// Payment provider. `None` disables billing (self-host default).
    pub payment: Option<Arc<dyn PaymentProvider>>,
    /// Transactional mailer. Always set; defaults to the logging adapter.
    pub mailer: Arc<dyn Mailer>,
    /// Process-local cache for public artifacts (sitemap). Never authoritative.
    pub cache: Arc<MemoryCache>,
}

impl AppCtx {
    /// Context with the system clock, test config and no external services.
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            clock: Arc::new(SystemClock),
            config: Arc::new(AppConfig::for_tests()),
            embedder: None,
            idp: None,
            payment: None,
            mailer: Arc::new(LogMailer::new()),
            cache: Arc::new(MemoryCache::default()),
        }
    }

    /// Context with an injected clock (tests).
    pub fn with_clock(pool: PgPool, clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            ..Self::new(pool)
        }
    }

    pub fn with_config(mut self, config: AppConfig) -> Self {
        self.config = Arc::new(config);
        self
    }

    pub fn with_embedder(mut self, embedder: Arc<dyn Embedder>) -> Self {
        self.embedder = Some(embedder);
        self
    }

    pub fn with_idp(mut self, idp: Arc<dyn IdentityProvider>) -> Self {
        self.idp = Some(idp);
        self
    }

    pub fn with_payment(mut self, payment: Arc<dyn PaymentProvider>) -> Self {
        self.payment = Some(payment);
        self
    }

    pub fn with_mailer(mut self, mailer: Arc<dyn Mailer>) -> Self {
        self.mailer = mailer;
        self
    }
}
