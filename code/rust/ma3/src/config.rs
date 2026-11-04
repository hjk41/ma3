use anyhow::{Context, Result, bail, ensure};
use secrecy::SecretString;
use serde::Serialize;
use std::{collections::BTreeMap, env, net::SocketAddr, path::PathBuf, time::Duration};
use url::Url;

pub const FLASH_MODEL: &str = "qwen3.7-text-embedding-flash";
pub const FLASH_DIMENSIONS: usize = 1024;
pub const QUERY_INSTRUCTION: &str = "Instruct: Given a technical troubleshooting question, retrieve passages that explain the relevant cause or solution.";
pub const EMBEDDING_FORMAT: &str = "ma3-record-v1-query-instruct-prefix-v1-l2-f32le";

/// Plan codes and their default per-account requests-per-minute allowances.
/// The database (`plans.rpm`) and `quota_overrides` remain the runtime authority;
/// these values are only used to seed/validate a fresh installation.
pub const DEFAULT_PLAN_RPM: &[(&str, u32)] =
    &[("free", 60), ("pro", 120), ("team", 300), ("team_stub", 120)];

// Intentionally no Debug/Serialize: URLs and credentials can contain secrets.
#[derive(Clone)]
pub struct Config {
    pub listen: SocketAddr,
    pub database_url: SecretString,
    pub embedding_api_key: Option<SecretString>,
    pub embedding_base_url: Url,
    pub embedding_batch_base_url: Url,
    pub embedding_model: String,
    pub embedding_dimensions: usize,
    pub embedding_timeout: Duration,
    pub embedding_total_budget: Duration,
    pub embedding_max_retries: u32,
    pub default_account_rpm: u32,
    pub plan_rpm: BTreeMap<String, u32>,
    pub public_base_url: Option<Url>,
    pub client_dir: PathBuf,
    pub service_version: String,
    pub instance_id: Option<String>,
    pub git_commit: Option<String>,
    pub disable_embeddings: bool,
    pub rate_limit_enabled: bool,
    pub metrics_enabled: bool,
    pub read_quota_enforce: bool,
    pub org_storage_quota_enforce: bool,
    pub mcp_oauth_redirect_uri_allowlist: Vec<String>,
    pub vector_scan_limit: usize,
    pub max_record_bytes: usize,
    pub max_keys_per_principal: usize,
    pub personal_library_quota_bytes_free: i64,
    pub personal_library_quota_bytes_paid: i64,
    pub principal_storage_tiers: std::collections::BTreeMap<String, String>,
    pub local_auth: bool,
    pub local_auth_open_registration: bool,
    pub dev_auth: bool,
    pub dev_api_key: SecretString,
    pub api_key_encryption_secret: SecretString,
    pub session_cookie: String,
    pub oauth_state_cookie: String,
    pub auth_admin_users: Vec<String>,
    pub writer_api_keys: Vec<String>,
    pub maintainer_api_keys: Vec<String>,
    pub oidc_enabled: bool,
    pub oidc_issuer: Option<String>,
    pub oidc_client_id: Option<String>,
    pub oidc_client_secret: Option<SecretString>,
    pub oidc_redirect_uri: Option<String>,
    pub oidc_post_logout_redirect_uri: Option<String>,
    pub oidc_account_url: Option<String>,
    pub oidc_path_compat: bool,
    pub auth_userinfo_cache_ttl_seconds: u64,
    pub billing_provider: String,
    pub stripe_secret_key: String,
    pub stripe_webhook_secret: String,
    pub stripe_api_base_url: String,
    pub stripe_price_pro: String,
    pub stripe_price_team: String,
    pub stripe_publishable_key: String,
    pub paid_principal_ids: Vec<String>,
    pub bootstrap_selfhost: bool,
    pub bootstrap_principal_id: String,
    pub bootstrap_display_name: String,
    pub skill_version: String,
    pub api_version: String,
    pub min_client_version: String,
    pub recommended_client_version: String,
    pub started_at: String,
    pub ranking: crate::ranking::RankingConfig,
}

#[derive(Serialize)]
pub struct PublicConfig<'a> {
    listen: String,
    database_backend: &'static str,
    embedding_model: &'a str,
    embedding_dimensions: usize,
    embedding_base_url: &'a Url,
    embedding_batch_base_url: &'a Url,
    embedding_format: &'static str,
    credential_configured: bool,
    default_account_rpm: u32,
    plan_rpm: &'a BTreeMap<String, u32>,
    rate_limit_enabled: bool,
    service_version: &'a str,
    git_commit: &'a Option<String>,
    disable_embeddings: bool,
}

pub fn env_string(name: &str, default: &str) -> String {
    env::var(name)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default.into())
}

pub fn env_bool(name: &str, default: bool) -> Result<bool> {
    match env::var(name) {
        Err(env::VarError::NotPresent) => Ok(default),
        Ok(raw) => match raw.trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok(true),
            "0" | "false" | "no" | "off" => Ok(false),
            _ => bail!("{name} must be a boolean"),
        },
        Err(_) => bail!("{name} must be UTF-8"),
    }
}

fn env_u32(name: &str, default: u32, min: u32, max: u32) -> Result<u32> {
    let value = env_u64(name, default as u64)?;
    let narrowed = u32::try_from(value).with_context(|| format!("{name} exceeds u32 range"))?;
    ensure!(
        (min..=max).contains(&narrowed),
        "{name} must be between {min} and {max}"
    );
    Ok(narrowed)
}

fn env_u64(name: &str, default: u64) -> Result<u64> {
    env_string(name, &default.to_string())
        .parse::<u64>()
        .with_context(|| format!("invalid {name}"))
}

fn endpoint(name: &str, default: &str) -> Result<Url> {
    let mut url =
        Url::parse(&env_string(name, default)).with_context(|| format!("invalid {name}"))?;
    ensure!(url.scheme() == "https", "{name} requires HTTPS");
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "{name} must not contain credentials, query or fragment"
    );
    ensure!(url.host_str().is_some(), "{name} requires a host");
    if !url.path().ends_with('/') {
        url.set_path(&format!("{}/", url.path()));
    }
    Ok(url)
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let dimensions = env_u64("MA3_EMBEDDING_DIM", FLASH_DIMENSIONS as u64)?;
        ensure!(
            dimensions == FLASH_DIMENSIONS as u64,
            "qwen3.7-text-embedding-flash vectors are {FLASH_DIMENSIONS}-dimensional; \
             MiniLM/384 and other vector spaces cannot be mixed"
        );
        let model = env_string("MA3_EMBEDDING_MODEL", FLASH_MODEL);
        ensure!(
            model == FLASH_MODEL,
            "MA3_EMBEDDING_MODEL must be {FLASH_MODEL}; no alternate embedding models are supported"
        );
        let timeout = env_u64("MA3_EMBEDDING_TIMEOUT_SEC", 15)?;
        ensure!(
            (1..=120).contains(&timeout),
            "embedding timeout must be 1..120 seconds"
        );
        let retries = env_u32("MA3_EMBEDDING_MAX_RETRIES", 2, 0, 5)?;
        let total_budget = env_u64("MA3_EMBEDDING_TOTAL_BUDGET_SEC", 5)?;
        ensure!(
            (1..=120).contains(&total_budget),
            "MA3_EMBEDDING_TOTAL_BUDGET_SEC must be 1..120 seconds"
        );

        let default_account_rpm = env_u32("MA3_ACCOUNT_RPM", 60, 1, 100_000)?;
        let mut plan_rpm = BTreeMap::new();
        for (code, default) in DEFAULT_PLAN_RPM {
            let name = format!("MA3_PLAN_RPM_{}", code.to_ascii_uppercase());
            let rpm = env_u32(&name, *default, 1, 100_000)?;
            plan_rpm.insert((*code).to_owned(), rpm);
        }

        let secret = ["MA3_EMBEDDING_API_KEY", "DASHSCOPE_API_KEY", "DASHSCOPE_KEY"]
            .into_iter()
            .find_map(|name| env::var(name).ok().filter(|s| !s.trim().is_empty()));

        let oidc_issuer_env = env_string("MA3_OIDC_ISSUER", "");
        let oidc_client_env = env_string("MA3_OIDC_CLIENT_ID", "");
        let oidc_secret_env = env_string("MA3_OIDC_CLIENT_SECRET", "");
        let oidc_explicit = env::var("MA3_OIDC_ENABLED").ok();
        let authing_issuer_env = env_string("MA3_AUTHING_ISSUER", "");
        let authing_app_env = env_string("MA3_AUTHING_APP_ID", "");
        let authing_secret_env = env_string("MA3_AUTHING_APP_SECRET", "");
        let using_oidc_prefix = !oidc_issuer_env.is_empty()
            || !oidc_client_env.is_empty()
            || !oidc_secret_env.is_empty()
            || oidc_explicit.is_some();
        let (oidc_enabled, oidc_issuer, oidc_client_id, oidc_client_secret,
             oidc_redirect_uri, oidc_post_logout_redirect_uri, oidc_account_url, oidc_path_compat) =
            if using_oidc_prefix {
                let enabled = match oidc_explicit.as_deref() {
                    Some(_) => env_bool("MA3_OIDC_ENABLED", false)?,
                    None => !oidc_issuer_env.is_empty()
                        && !oidc_client_env.is_empty()
                        && !oidc_secret_env.is_empty(),
                };
                (
                    enabled,
                    (!oidc_issuer_env.is_empty()).then_some(oidc_issuer_env),
                    (!oidc_client_env.is_empty()).then_some(oidc_client_env),
                    (!oidc_secret_env.is_empty()).then(|| SecretString::from(oidc_secret_env)),
                    env::var("MA3_OIDC_REDIRECT_URI").ok().filter(|s| !s.trim().is_empty())
                        .or_else(|| env::var("MA3_AUTHING_REDIRECT_URI").ok().filter(|s| !s.trim().is_empty())),
                    env::var("MA3_OIDC_POST_LOGOUT_REDIRECT_URI").ok().filter(|s| !s.trim().is_empty())
                        .or_else(|| env::var("MA3_AUTHING_POST_LOGOUT_REDIRECT_URI").ok().filter(|s| !s.trim().is_empty())),
                    env::var("MA3_OIDC_ACCOUNT_URL").ok().filter(|s| !s.trim().is_empty())
                        .or_else(|| env::var("MA3_AUTHING_ACCOUNT_URL").ok().filter(|s| !s.trim().is_empty())),
                    env_bool("MA3_OIDC_AUTHING_PATH_COMPAT", false)?,
                )
            } else {
                (
                    env_bool("MA3_AUTHING_ENABLED", false)?,
                    (!authing_issuer_env.is_empty()).then_some(authing_issuer_env),
                    (!authing_app_env.is_empty()).then_some(authing_app_env),
                    (!authing_secret_env.is_empty()).then(|| SecretString::from(authing_secret_env)),
                    env::var("MA3_AUTHING_REDIRECT_URI").ok().filter(|s| !s.trim().is_empty()),
                    env::var("MA3_AUTHING_POST_LOGOUT_REDIRECT_URI").ok().filter(|s| !s.trim().is_empty()),
                    env::var("MA3_AUTHING_ACCOUNT_URL").ok().filter(|s| !s.trim().is_empty()),
                    true,
                )
            };

        let database_url = env_string("MA3_DATABASE_URL", "sqlite:///./data/ma3.db");
        ensure!(
            database_url.starts_with("sqlite:")
                || database_url.starts_with("postgresql:")
                || database_url.starts_with("postgres:"),
            "unsupported database driver"
        );

        Ok(Self {
            listen: env_string("MA3_LISTEN", "127.0.0.1:8001")
                .parse()
                .context("invalid MA3_LISTEN")?,
            database_url: SecretString::from(database_url),
            embedding_api_key: secret.map(SecretString::from),
            embedding_base_url: endpoint(
                "MA3_EMBEDDING_BASE_URL",
                "https://dashscope.aliyuncs.com/compatible-mode/v1/",
            )?,
            embedding_batch_base_url: endpoint(
                "MA3_EMBEDDING_BATCH_BASE_URL",
                "https://dashscope.aliyuncs.com/compatible-mode/v1/",
            )?,
            embedding_model: model,
            embedding_dimensions: dimensions as usize,
            embedding_timeout: Duration::from_secs(timeout),
            embedding_total_budget: Duration::from_secs(total_budget),
            embedding_max_retries: retries,
            default_account_rpm,
            plan_rpm,
            public_base_url: env::var("MA3_PUBLIC_BASE_URL")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|s| Url::parse(&s))
                .transpose()
                .context("invalid MA3_PUBLIC_BASE_URL")?,
            client_dir: env_string("MA3_CLIENT_DIR", "code/client").into(),
            service_version: env_string("MA3_SERVICE_VERSION", "1.0.0"),
            instance_id: env::var("MA3_INSTANCE_ID")
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
            git_commit: env::var("MA3_GIT_COMMIT").ok(),
            disable_embeddings: env_bool("MA3_DISABLE_EMBEDDINGS", false)?,
            rate_limit_enabled: env_bool("MA3_RATE_LIMIT_ENABLED", true)?,
            metrics_enabled: env_bool("MA3_METRICS_ENABLED", false)?,
            read_quota_enforce: env_bool("MA3_READ_QUOTA_ENFORCE", false)?,
            org_storage_quota_enforce: env_bool("MA3_ORG_STORAGE_QUOTA_ENFORCE", false)?,
            mcp_oauth_redirect_uri_allowlist: env_string(
                "MA3_MCP_OAUTH_REDIRECT_URI_ALLOWLIST",
                "",
            )
            .split(',')
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .collect(),
            vector_scan_limit: env_u64("MA3_VECTOR_SCAN_LIMIT", 500)? as usize,
            max_record_bytes: env_u64("MA3_MAX_RECORD_BYTES", 102_400)? as usize,
            max_keys_per_principal: env_u64("MA3_MAX_KEYS_PER_PRINCIPAL", 10)? as usize,
            personal_library_quota_bytes_free: env_u64("MA3_PERSONAL_LIBRARY_QUOTA_BYTES_FREE", 10 * 1024 * 1024)? as i64,
            personal_library_quota_bytes_paid: env_u64("MA3_PERSONAL_LIBRARY_QUOTA_BYTES_PAID", 100 * 1024 * 1024)? as i64,
            principal_storage_tiers: env_string("MA3_PRINCIPAL_STORAGE_TIERS", "")
                .split(',')
                .filter_map(|entry| entry.split_once('='))
                .map(|(principal, tier)| (principal.trim().to_owned(), tier.trim().to_owned()))
                .filter(|(principal, tier)| !principal.is_empty() && !tier.is_empty())
                .collect(),
            local_auth: env_bool("MA3_LOCAL_AUTH", true)?,
            local_auth_open_registration: env_bool("MA3_LOCAL_AUTH_OPEN_REGISTRATION", true)?,
            dev_auth: env_bool("MA3_DEV_AUTH", false)?,
            dev_api_key: SecretString::from(env_string("MA3_DEV_API_KEY", "ma3dev")),
            api_key_encryption_secret: SecretString::from(
                env::var("MA3_API_KEY_ENCRYPTION_SECRET")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| env::var("MA3_OIDC_CLIENT_SECRET").ok().filter(|s| !s.trim().is_empty()))
                    .or_else(|| env::var("MA3_AUTHING_APP_SECRET").ok().filter(|s| !s.trim().is_empty()))
                    .unwrap_or_else(|| "ma3-dev-insecure-key-encryption".to_owned()),
            ),
            session_cookie: env_string("MA3_AUTH_SESSION_COOKIE", "ma3_session"),
            oauth_state_cookie: env_string("MA3_AUTH_OAUTH_STATE_COOKIE", "ma3_oauth_state"),
            auth_admin_users: env_string("MA3_AUTH_ADMIN_USERS", "")
                .split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect(),
            writer_api_keys: env_string("MA3_WRITER_API_KEYS", "")
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
            maintainer_api_keys: env_string("MA3_MAINTAINER_API_KEYS", "")
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
            oidc_enabled,
            oidc_issuer,
            oidc_client_id,
            oidc_client_secret,
            oidc_redirect_uri,
            oidc_post_logout_redirect_uri,
            oidc_account_url,
            oidc_path_compat,
            auth_userinfo_cache_ttl_seconds: env_u64("MA3_AUTH_USERINFO_CACHE_TTL_SECONDS", 60)?.max(1),
            billing_provider: env_string("MA3_BILLING_PROVIDER", "none"),
            stripe_secret_key: env_string("MA3_STRIPE_SECRET_KEY", ""),
            stripe_webhook_secret: env_string("MA3_STRIPE_WEBHOOK_SECRET", ""),
            stripe_api_base_url: env_string("MA3_STRIPE_API_BASE_URL", "https://api.stripe.com/v1")
                .trim_end_matches('/')
                .to_owned(),
            stripe_price_pro: env_string("MA3_STRIPE_PRICE_PRO", ""),
            stripe_price_team: env_string("MA3_STRIPE_PRICE_TEAM", ""),
            stripe_publishable_key: env_string("MA3_STRIPE_PUBLISHABLE_KEY", ""),
            paid_principal_ids: env_string("MA3_PAID_PRINCIPAL_IDS", "")
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
            bootstrap_selfhost: env_bool("MA3_BOOTSTRAP_SELFHOST", true)?,
            bootstrap_principal_id: env_string("MA3_BOOTSTRAP_PRINCIPAL_ID", "user:selfhost-admin"),
            bootstrap_display_name: env_string("MA3_BOOTSTRAP_DISPLAY_NAME", "Self-host Admin"),
            skill_version: env_string("MA3_SKILL_VERSION", "1.6.1"),
            api_version: "v1".to_owned(),
            min_client_version: env_string("MA3_MIN_CLIENT_VERSION", "1.0.0"),
            recommended_client_version: env_string("MA3_RECOMMENDED_CLIENT_VERSION", "1.6.1"),
            started_at: chrono::Utc::now().to_rfc3339(),
            ranking: parse_ranking()?,
        })
    }

    pub fn database_backend(&self) -> &'static str {
        if self.database_url.expose_secret().starts_with("sqlite:") {
            "sqlite"
        } else {
            "postgresql"
        }
    }

    pub fn oidc_configured(&self) -> bool {
        self.oidc_enabled
            && self.oidc_issuer.as_ref().is_some_and(|s| !s.is_empty())
            && self.oidc_client_id.as_ref().is_some_and(|s| !s.is_empty())
            && self.oidc_client_secret.is_some()
    }

    pub fn portal_auth_enabled(&self) -> bool {
        self.oidc_configured() || (self.local_auth && !self.oidc_configured())
    }

    pub fn local_auth_enabled(&self) -> bool {
        self.local_auth && !self.oidc_configured()
    }

    pub fn oidc_issuer_base(&self) -> String {
        let issuer = self.oidc_issuer.as_deref().unwrap_or("").trim_end_matches('/');
        if self.oidc_path_compat && !issuer.ends_with("/oidc") {
            format!("{issuer}/oidc")
        } else {
            issuer.to_owned()
        }
    }

    pub fn resolve_oidc_redirect_uri(&self) -> String {
        self.oidc_redirect_uri.clone().unwrap_or_else(|| {
            let base = self
                .public_base_url
                .as_ref()
                .map(|url| url.as_str().trim_end_matches('/').to_owned())
                .unwrap_or_else(|| "http://127.0.0.1:8000".to_owned());
            format!("{base}/auth/callback")
        })
    }

    pub fn resolve_oidc_post_logout_redirect_uri(&self) -> String {
        self.oidc_post_logout_redirect_uri.clone().unwrap_or_else(|| {
            let base = self
                .public_base_url
                .as_ref()
                .map(|url| url.as_str().trim_end_matches('/').to_owned())
                .unwrap_or_else(|| "http://127.0.0.1:8000".to_owned());
            format!("{base}/ui/home/")
        })
    }

    pub fn resolve_oidc_account_url(&self) -> String {
        if let Some(url) = &self.oidc_account_url {
            return url.clone();
        }
        let base = self.oidc_issuer_base();
        if let Some(stripped) = base.strip_suffix("/oidc") {
            format!("{stripped}/u")
        } else {
            String::new()
        }
    }

    pub fn plan_rpm_for(&self, plan_code: &str) -> u32 {
        self.plan_rpm
            .get(plan_code)
            .copied()
            .unwrap_or(self.default_account_rpm)
    }

    pub fn public(&self) -> PublicConfig<'_> {
        PublicConfig {
            listen: self.listen.to_string(),
            database_backend: self.database_backend(),
            embedding_model: &self.embedding_model,
            embedding_dimensions: self.embedding_dimensions,
            embedding_base_url: &self.embedding_base_url,
            embedding_batch_base_url: &self.embedding_batch_base_url,
            embedding_format: EMBEDDING_FORMAT,
            credential_configured: self.embedding_api_key.is_some(),
            default_account_rpm: self.default_account_rpm,
            plan_rpm: &self.plan_rpm,
            rate_limit_enabled: self.rate_limit_enabled,
            service_version: &self.service_version,
            git_commit: &self.git_commit,
            disable_embeddings: self.disable_embeddings,
        }
    }
}

use secrecy::ExposeSecret;

fn env_f64(name: &str, default: f64) -> Result<f64> {
    env_string(name, &default.to_string())
        .parse::<f64>()
        .with_context(|| format!("invalid {name}"))
}

pub fn parse_ranking() -> Result<crate::ranking::RankingConfig> {
    let config = crate::ranking::RankingConfig {
        wilson_z: env_f64("MA3_SEARCH_WILSON_Z", 1.96)?,
        t_high: env_f64("MA3_SEARCH_T_HIGH", 0.65)?,
        t_mid: env_f64("MA3_SEARCH_T_MID", 0.5)?,
        t_floor: env_f64("MA3_SEARCH_T_FLOOR", 0.25)?,
        rel_min: env_f64("MA3_SEARCH_REL_MIN", 0.35)?,
        epsilon: env_f64("MA3_SEARCH_EPSILON", 0.05)?,
        delta: env_f64("MA3_SEARCH_DELTA", 0.10)?,
        q_verified: env_f64("MA3_SEARCH_Q_VERIFIED", 0.02)?,
        q_lean: env_f64("MA3_SEARCH_Q_LEAN", 0.02)?,
        recency_tau_days: env_f64("MA3_SEARCH_RECENCY_TAU_DAYS", 180.0)?,
        hide_clearly_wrong: env_bool("MA3_SEARCH_HIDE_CLEARLY_WRONG", true)?,
    };
    config.validate()?;
    Ok(config)
}
