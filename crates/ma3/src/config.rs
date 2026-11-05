//! Typed configuration loaded from environment variables (architecture §12).

use std::env;
use std::fmt;
use std::net::SocketAddr;

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose;
use serde::Serialize;
use serde_json::{Value, json};

/// Deployment mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Saas,
    Selfhost,
}

impl Mode {
    fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "saas" => Ok(Self::Saas),
            "selfhost" | "self-host" => Ok(Self::Selfhost),
            other => bail!("MA3_MODE must be 'saas' or 'selfhost', got {other:?}"),
        }
    }
}

/// A 32-byte secret used for key encryption and session signing.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretKey([u8; 32]);

impl SecretKey {
    /// Parse either 64 hex characters or base64 (standard/url-safe, padded or not).
    pub fn parse(raw: &str) -> Result<Self> {
        let raw = raw.trim();
        if raw.is_empty() {
            bail!("MA3_SECRET_KEY is empty");
        }

        let bytes = if raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
            hex::decode(raw).context("MA3_SECRET_KEY is not valid hex")?
        } else {
            let engines = [
                general_purpose::STANDARD,
                general_purpose::STANDARD_NO_PAD,
                general_purpose::URL_SAFE,
                general_purpose::URL_SAFE_NO_PAD,
            ];
            engines
                .iter()
                .find_map(|engine| engine.decode(raw).ok())
                .context("MA3_SECRET_KEY must be 32 bytes encoded as hex or base64")?
        };

        if bytes.len() != 32 {
            bail!(
                "MA3_SECRET_KEY must decode to exactly 32 bytes (got {})",
                bytes.len()
            );
        }

        let mut key = [0u8; 32];
        key.copy_from_slice(&bytes);
        Ok(Self(key))
    }

    /// Raw key bytes.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<set>")
    }
}

/// SaaS login provider configuration.
#[derive(Debug, Clone)]
pub struct AuthingConfig {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
}

/// Optional self-hosted OIDC configuration.
#[derive(Debug, Clone)]
pub struct OidcConfig {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
}

/// Embedding provider configuration.
#[derive(Debug, Clone)]
pub struct EmbeddingConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub dim: u16,
}

/// Paddle billing configuration.
///
/// Billing is disabled unless `MA3_PADDLE_API_KEY` is set. Price ids are
/// optional at startup so self-host deployments can leave billing off; a
/// missing id only fails the checkout that needs it.
#[derive(Debug, Clone)]
pub struct PaddleConfig {
    pub api_key: String,
    pub webhook_secret: Option<String>,
    pub client_token: Option<String>,
    pub env: String,
    pub base_url: Option<String>,
    pub product_id: Option<String>,
    pub team_usd_month: Option<String>,
    pub team_usd_year: Option<String>,
    pub team_cny_month: Option<String>,
    pub team_cny_year: Option<String>,
    pub prepaid_cny_month: Option<String>,
    pub prepaid_cny_year: Option<String>,
}

/// Transactional mail configuration.
#[derive(Debug, Clone)]
pub struct MailConfig {
    pub provider: String,
    pub api_key: String,
    pub from: String,
}

/// Complete runtime configuration.
#[derive(Debug, Clone)]
pub struct Config {
    pub mode: Mode,
    pub database_url: String,
    pub public_base_url: String,
    pub secret_key: Option<SecretKey>,
    pub admin_user_ids: Vec<String>,
    pub bind: SocketAddr,
    pub worker_concurrency: usize,
    pub db_max_connections: u32,
    pub service_version: Option<String>,
    pub metrics_token: Option<String>,
    pub commons_enabled: bool,
    pub log_format_json: bool,
    pub legal_operator_name: String,
    pub contact_email: String,
    pub legal_effective_date: String,
    pub legal_draft: bool,
    pub authing: Option<AuthingConfig>,
    pub oidc: Option<OidcConfig>,
    pub embedding: Option<EmbeddingConfig>,
    pub paddle: Option<PaddleConfig>,
    pub mail: Option<MailConfig>,
}

impl Config {
    /// Load and validate configuration from the process environment.
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(env_opt)
    }

    /// Load configuration through an arbitrary lookup (unit tests).
    fn from_lookup<F>(get: F) -> Result<Self>
    where
        F: Fn(&str) -> Result<Option<String>>,
    {
        let get = &get;
        let mode = match get("MA3_MODE")? {
            Some(raw) => Mode::parse(&raw)?,
            None => Mode::Saas,
        };

        let database_url = get("MA3_DATABASE_URL")?
            .or(get("DATABASE_URL")?)
            .context("MA3_DATABASE_URL (or DATABASE_URL) is required")?;

        let public_base_url =
            get("MA3_PUBLIC_BASE_URL")?.unwrap_or_else(|| "http://localhost:8000".to_string());
        url::Url::parse(&public_base_url).with_context(|| {
            format!("MA3_PUBLIC_BASE_URL is not a valid URL: {public_base_url}")
        })?;

        let secret_key = match get("MA3_SECRET_KEY")? {
            Some(raw) => Some(SecretKey::parse(&raw)?),
            None => None,
        };

        let admin_user_ids = get("MA3_ADMIN_USER_IDS")?
            .map(|raw| {
                raw.split(',')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();

        // Blue/green starts instances with MA3_LISTEN; operators may also set
        // MA3_BIND explicitly. MA3_BIND wins when both are present.
        let bind_raw = get("MA3_BIND")?
            .or(get("MA3_LISTEN")?)
            .unwrap_or_else(|| "127.0.0.1:8000".to_string());
        let bind = bind_raw.parse::<SocketAddr>().with_context(|| {
            format!("MA3_BIND/MA3_LISTEN must be a socket address, got {bind_raw}")
        })?;

        let worker_concurrency = match get("MA3_WORKER_CONCURRENCY")? {
            Some(raw) => raw
                .parse::<usize>()
                .context("MA3_WORKER_CONCURRENCY must be a positive integer")?,
            None => 4,
        };
        if worker_concurrency == 0 {
            bail!("MA3_WORKER_CONCURRENCY must be greater than zero");
        }

        let db_max_connections = match get("MA3_DB_MAX_CONNECTIONS")? {
            Some(raw) => raw
                .parse::<u32>()
                .context("MA3_DB_MAX_CONNECTIONS must be a positive integer")?,
            None => 20,
        };
        if db_max_connections == 0 {
            bail!("MA3_DB_MAX_CONNECTIONS must be greater than zero");
        }

        let service_version = get("MA3_SERVICE_VERSION")?;
        let metrics_token = get("MA3_METRICS_TOKEN")?;

        let commons_enabled = match get("MA3_COMMONS_ENABLED")? {
            Some(raw) => parse_bool("MA3_COMMONS_ENABLED", &raw)?,
            None => mode == Mode::Saas,
        };

        let log_format_json = get("MA3_LOG_FORMAT")?
            .map(|raw| raw.eq_ignore_ascii_case("json"))
            .unwrap_or(false);

        let legal_operator_name =
            get("MA3_LEGAL_OPERATOR_NAME")?.unwrap_or_else(|| "ma3".to_owned());
        let contact_email =
            get("MA3_CONTACT_EMAIL")?.unwrap_or_else(|| "support@ma3.io".to_owned());
        let legal_effective_date =
            get("MA3_LEGAL_EFFECTIVE_DATE")?.unwrap_or_else(|| "2026-11-05".to_owned());
        let legal_draft = match get("MA3_LEGAL_DRAFT")? {
            Some(raw) => parse_bool("MA3_LEGAL_DRAFT", &raw)?,
            None => true,
        };

        let authing = load_authing(get)?;
        let oidc = load_oidc(get)?;
        let embedding = load_embedding(get)?;
        let paddle = load_paddle(get)?;
        let mail = load_mail(get)?;

        Ok(Self {
            mode,
            database_url,
            public_base_url,
            secret_key,
            admin_user_ids,
            bind,
            worker_concurrency,
            db_max_connections,
            service_version,
            metrics_token,
            commons_enabled,
            log_format_json,
            legal_operator_name,
            contact_email,
            legal_effective_date,
            legal_draft,
            authing,
            oidc,
            embedding,
            paddle,
            mail,
        })
    }

    /// Require `MA3_SECRET_KEY` for commands that touch credentials.
    pub fn require_secret_key(&self) -> Result<&SecretKey> {
        self.secret_key
            .as_ref()
            .context("MA3_SECRET_KEY is required for serve and migrate-v1")
    }

    /// Reported by `/healthz` and `ma3_whoami`.
    pub fn reported_version(&self) -> String {
        self.service_version
            .clone()
            .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned())
    }

    /// Application-level config handed to `ma3-app` services.
    pub fn app_config(&self) -> Result<ma3_app::context::AppConfig> {
        Ok(ma3_app::context::AppConfig {
            mode: match self.mode {
                Mode::Saas => ma3_app::context::Mode::Saas,
                Mode::Selfhost => ma3_app::context::Mode::SelfHost,
            },
            public_base_url: url::Url::parse(&self.public_base_url)
                .with_context(|| format!("invalid public base URL: {}", self.public_base_url))?,
            secret_key: self.secret_key.as_ref().map(|key| *key.as_bytes()),
            admin_user_ids: self.admin_user_ids.iter().cloned().collect(),
            commons_enabled: self.commons_enabled,
            dedupe_block: 0.85,
            dedupe_warn: 0.80,
            service_version: self.service_version.clone(),
            metrics_token: self.metrics_token.clone(),
            legal_operator_name: self.legal_operator_name.clone(),
            contact_email: self.contact_email.clone(),
            legal_effective_date: self.legal_effective_date.clone(),
            legal_draft: self.legal_draft,
        })
    }

    /// Configuration rendered as JSON with every secret masked.
    pub fn redacted(&self) -> Value {
        json!({
            "mode": self.mode,
            "database_url": mask_present(&self.database_url),
            "public_base_url": self.public_base_url,
            "secret_key": if self.secret_key.is_some() { "<set>" } else { "<unset>" },
            "admin_user_ids": self.admin_user_ids,
            "bind": self.bind.to_string(),
            "worker_concurrency": self.worker_concurrency,
            "db_max_connections": self.db_max_connections,
            "service_version": self.service_version,
            "metrics_token": if self.metrics_token.is_some() { "<set>" } else { "<unset>" },
            "commons_enabled": self.commons_enabled,
            "log_format": if self.log_format_json { "json" } else { "pretty" },
            "legal_operator_name": self.legal_operator_name,
            "contact_email": self.contact_email,
            "legal_effective_date": self.legal_effective_date,
            "legal_draft": self.legal_draft,
            "authing": self.authing.as_ref().map(|c| json!({
                "issuer": c.issuer,
                "client_id": c.client_id,
                "client_secret": "<set>",
            })),
            "oidc": self.oidc.as_ref().map(|c| json!({
                "issuer": c.issuer,
                "client_id": c.client_id,
                "client_secret": "<set>",
            })),
            "embedding": self.embedding.as_ref().map(|c| json!({
                "base_url": c.base_url,
                "api_key": "<set>",
                "model": c.model,
                "dim": c.dim,
            })),
            "paddle": self.paddle.as_ref().map(|c| json!({
                "api_key": "<set>",
                "webhook_secret": if c.webhook_secret.is_some() { "<set>" } else { "<unset>" },
                "client_token": if c.client_token.is_some() { "<set>" } else { "<unset>" },
                "env": c.env,
                "base_url": c.base_url,
                "product_id": c.product_id,
                "team_usd_month": c.team_usd_month,
                "team_usd_year": c.team_usd_year,
                "team_cny_month": c.team_cny_month,
                "team_cny_year": c.team_cny_year,
                "prepaid_cny_month": c.prepaid_cny_month,
                "prepaid_cny_year": c.prepaid_cny_year,
            })),
            "mail": self.mail.as_ref().map(|c| json!({
                "provider": c.provider,
                "api_key": if c.api_key.is_empty() { "<unset>" } else { "<set>" },
                "from": c.from,
            })),
        })
    }
}

fn mask_present<T: AsRef<str>>(value: T) -> &'static str {
    if value.as_ref().is_empty() {
        "<unset>"
    } else {
        "<set>"
    }
}

fn env_opt(name: &str) -> Result<Option<String>> {
    match env::var(name) {
        Ok(value) if value.trim().is_empty() => Ok(None),
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => bail!("{name} is not valid unicode"),
    }
}

fn parse_bool(name: &str, raw: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => bail!("{name} must be a boolean, got {other:?}"),
    }
}

fn required_group(
    group: &str,
    values: &[(&'static str, Option<String>)],
) -> Result<Option<Vec<String>>> {
    if values.iter().all(|(_, value)| value.is_none()) {
        return Ok(None);
    }

    let mut collected = Vec::with_capacity(values.len());
    for (name, value) in values {
        let value = value
            .clone()
            .with_context(|| format!("{name} is required when {group} is configured"))?;
        collected.push(value);
    }
    Ok(Some(collected))
}

fn load_authing<F>(get: &F) -> Result<Option<AuthingConfig>>
where
    F: Fn(&str) -> Result<Option<String>>,
{
    // v1 used APP_ID / APP_SECRET; accept both names so the production env
    // file can be reused during cutover.
    let client_id = get("MA3_AUTHING_CLIENT_ID")?.or(get("MA3_AUTHING_APP_ID")?);
    let client_secret = get("MA3_AUTHING_CLIENT_SECRET")?.or(get("MA3_AUTHING_APP_SECRET")?);
    let Some(values) = required_group(
        "Authing",
        &[
            ("MA3_AUTHING_ISSUER", get("MA3_AUTHING_ISSUER")?),
            ("MA3_AUTHING_CLIENT_ID (or MA3_AUTHING_APP_ID)", client_id),
            (
                "MA3_AUTHING_CLIENT_SECRET (or MA3_AUTHING_APP_SECRET)",
                client_secret,
            ),
        ],
    )?
    else {
        return Ok(None);
    };

    Ok(Some(AuthingConfig {
        issuer: values[0].clone(),
        client_id: values[1].clone(),
        client_secret: values[2].clone(),
    }))
}

fn load_oidc<F>(get: &F) -> Result<Option<OidcConfig>>
where
    F: Fn(&str) -> Result<Option<String>>,
{
    let Some(values) = required_group(
        "OIDC",
        &[
            ("MA3_OIDC_ISSUER", get("MA3_OIDC_ISSUER")?),
            ("MA3_OIDC_CLIENT_ID", get("MA3_OIDC_CLIENT_ID")?),
            ("MA3_OIDC_CLIENT_SECRET", get("MA3_OIDC_CLIENT_SECRET")?),
        ],
    )?
    else {
        return Ok(None);
    };

    Ok(Some(OidcConfig {
        issuer: values[0].clone(),
        client_id: values[1].clone(),
        client_secret: values[2].clone(),
    }))
}

fn load_embedding<F>(get: &F) -> Result<Option<EmbeddingConfig>>
where
    F: Fn(&str) -> Result<Option<String>>,
{
    let dim = get("MA3_EMBEDDING_DIM")?;
    let Some(values) = required_group(
        "embedding",
        &[
            ("MA3_EMBEDDING_BASE_URL", get("MA3_EMBEDDING_BASE_URL")?),
            ("MA3_EMBEDDING_API_KEY", get("MA3_EMBEDDING_API_KEY")?),
            ("MA3_EMBEDDING_MODEL", get("MA3_EMBEDDING_MODEL")?),
            ("MA3_EMBEDDING_DIM", dim.clone()),
        ],
    )?
    else {
        return Ok(None);
    };

    let dim = values[3]
        .parse::<u16>()
        .context("MA3_EMBEDDING_DIM must be a positive integer")?;
    if dim == 0 {
        bail!("MA3_EMBEDDING_DIM must be greater than zero");
    }

    Ok(Some(EmbeddingConfig {
        base_url: values[0].clone(),
        api_key: values[1].clone(),
        model: values[2].clone(),
        dim,
    }))
}

fn load_paddle<F>(get: &F) -> Result<Option<PaddleConfig>>
where
    F: Fn(&str) -> Result<Option<String>>,
{
    let Some(api_key) = get("MA3_PADDLE_API_KEY")? else {
        return Ok(None);
    };
    let env = get("MA3_PADDLE_ENV")?.unwrap_or_else(|| "sandbox".to_owned());
    match env.trim().to_ascii_lowercase().as_str() {
        "sandbox" | "live" | "production" => {}
        other => bail!("MA3_PADDLE_ENV must be 'sandbox' or 'live', got {other:?}"),
    }

    Ok(Some(PaddleConfig {
        api_key,
        webhook_secret: get("MA3_PADDLE_WEBHOOK_SECRET")?,
        client_token: get("MA3_PADDLE_CLIENT_TOKEN")?,
        env,
        base_url: get("MA3_PADDLE_BASE_URL")?,
        product_id: get("MA3_PADDLE_PRODUCT_ID")?,
        team_usd_month: get("MA3_PADDLE_PRICE_TEAM_USD_MONTH")?,
        team_usd_year: get("MA3_PADDLE_PRICE_TEAM_USD_YEAR")?,
        team_cny_month: get("MA3_PADDLE_PRICE_TEAM_CNY_MONTH")?,
        team_cny_year: get("MA3_PADDLE_PRICE_TEAM_CNY_YEAR")?,
        prepaid_cny_month: get("MA3_PADDLE_PRICE_PREPAID_CNY_MONTH")?,
        prepaid_cny_year: get("MA3_PADDLE_PRICE_PREPAID_CNY_YEAR")?,
    }))
}

fn load_mail<F>(get: &F) -> Result<Option<MailConfig>>
where
    F: Fn(&str) -> Result<Option<String>>,
{
    // Logging is the self-host/dev default: no provider and no key required.
    let provider = get("MA3_MAIL_PROVIDER")?.unwrap_or_else(|| "log".to_owned());
    let provider = provider.trim().to_ascii_lowercase();
    if provider != "log" && provider != "resend" {
        bail!("MA3_MAIL_PROVIDER must be 'resend' or 'log', got {provider:?}");
    }
    let api_key = get("MA3_RESEND_API_KEY")?
        .or(get("MA3_MAIL_API_KEY")?)
        .unwrap_or_default();
    if provider == "resend" && api_key.is_empty() {
        bail!("MA3_RESEND_API_KEY is required when MA3_MAIL_PROVIDER=resend");
    }
    let from = get("MA3_MAIL_FROM")?.unwrap_or_else(|| "ma3 <noreply@ma3.io>".to_owned());
    Ok(Some(MailConfig {
        provider,
        api_key,
        from,
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn load(values: &[(String, String)]) -> Result<Config> {
        let map: HashMap<String, String> = values.iter().cloned().collect();
        Config::from_lookup(|name| Ok(map.get(name).cloned()))
    }

    fn base(values: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut all = vec![(
            "MA3_DATABASE_URL".to_owned(),
            "postgres://localhost/ma3".to_owned(),
        )];
        all.extend(
            values
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned())),
        );
        all
    }

    #[test]
    fn bind_defaults_to_loopback_8000() {
        let config = load(&base(&[])).expect("config");
        assert_eq!(config.bind.to_string(), "127.0.0.1:8000");
    }

    #[test]
    fn bind_prefers_ma3_bind_over_ma3_listen() {
        let config = load(&base(&[
            ("MA3_BIND", "0.0.0.0:9000"),
            ("MA3_LISTEN", "127.0.0.1:8001"),
        ]))
        .expect("config");
        assert_eq!(config.bind.to_string(), "0.0.0.0:9000");
    }

    #[test]
    fn listen_is_the_bluegreen_fallback() {
        let config = load(&base(&[("MA3_LISTEN", "127.0.0.1:8001")])).expect("config");
        assert_eq!(config.bind.to_string(), "127.0.0.1:8001");
    }

    #[test]
    fn secret_key_is_optional_but_required_on_demand() {
        let config = load(&base(&[])).expect("config");
        assert!(config.secret_key.is_none());
        assert!(config.require_secret_key().is_err());

        let raw = "a".repeat(64);
        let config = load(&base(&[("MA3_SECRET_KEY", raw.as_str())])).expect("config");
        assert_eq!(
            config.require_secret_key().expect("key").as_bytes().len(),
            32
        );
    }

    #[test]
    fn authing_accepts_v1_app_id_names() {
        let config = load(&base(&[
            ("MA3_AUTHING_ISSUER", "https://authing.example"),
            ("MA3_AUTHING_APP_ID", "v1-client"),
            ("MA3_AUTHING_APP_SECRET", "v1-secret"),
        ]))
        .expect("config");
        let authing = config.authing.expect("authing");
        assert_eq!(authing.client_id, "v1-client");
        assert_eq!(authing.client_secret, "v1-secret");
    }

    #[test]
    fn authing_prefers_v2_names() {
        let config = load(&base(&[
            ("MA3_AUTHING_ISSUER", "https://authing.example"),
            ("MA3_AUTHING_CLIENT_ID", "v2-client"),
            ("MA3_AUTHING_CLIENT_SECRET", "v2-secret"),
            ("MA3_AUTHING_APP_ID", "v1-client"),
            ("MA3_AUTHING_APP_SECRET", "v1-secret"),
        ]))
        .expect("config");
        let authing = config.authing.expect("authing");
        assert_eq!(authing.client_id, "v2-client");
        assert_eq!(authing.client_secret, "v2-secret");
    }

    #[test]
    fn db_max_connections_defaults_and_validates() {
        let config = load(&base(&[])).expect("config");
        assert_eq!(config.db_max_connections, 20);

        let config = load(&base(&[("MA3_DB_MAX_CONNECTIONS", "7")])).expect("config");
        assert_eq!(config.db_max_connections, 7);

        assert!(load(&base(&[("MA3_DB_MAX_CONNECTIONS", "0")])).is_err());
        assert!(load(&base(&[("MA3_DB_MAX_CONNECTIONS", "many")])).is_err());
    }

    #[test]
    fn service_version_and_metrics_token_are_optional() {
        let config = load(&base(&[])).expect("config");
        assert_eq!(config.reported_version(), env!("CARGO_PKG_VERSION"));
        assert!(config.metrics_token.is_none());

        let config = load(&base(&[
            ("MA3_SERVICE_VERSION", "2.0.0+abc"),
            ("MA3_METRICS_TOKEN", "scrape-me"),
        ]))
        .expect("config");
        assert_eq!(config.reported_version(), "2.0.0+abc");
        assert_eq!(config.metrics_token.as_deref(), Some("scrape-me"));
    }

    #[test]
    fn paddle_is_optional_and_redacted() {
        let config = load(&base(&[])).expect("config");
        assert!(config.paddle.is_none());

        let config = load(&base(&[
            ("MA3_PADDLE_API_KEY", "pdl_live_supersecret"),
            ("MA3_PADDLE_WEBHOOK_SECRET", "whsec_supersecret"),
            ("MA3_PADDLE_CLIENT_TOKEN", "client_supersecret"),
            ("MA3_PADDLE_PRICE_TEAM_CNY_MONTH", "pri_123"),
        ]))
        .expect("config");
        let paddle = config.paddle.as_ref().expect("paddle");
        assert_eq!(paddle.env, "sandbox");
        let redacted = config.redacted();
        assert_eq!(redacted["paddle"]["api_key"], "<set>");
        assert_eq!(redacted["paddle"]["webhook_secret"], "<set>");
        assert!(!redacted.to_string().contains("supersecret"));
    }

    #[test]
    fn paddle_rejects_an_unknown_environment() {
        assert!(
            load(&base(&[
                ("MA3_PADDLE_API_KEY", "key"),
                ("MA3_PADDLE_ENV", "staging"),
            ]))
            .is_err()
        );
    }

    #[test]
    fn legal_config_has_operator_defaults() {
        let config = load(&base(&[])).expect("config");
        assert_eq!(config.legal_operator_name, "ma3");
        assert_eq!(config.contact_email, "support@ma3.io");
        assert_eq!(config.legal_effective_date, "2026-11-05");
        assert!(config.legal_draft);
    }

    #[test]
    fn legal_config_reads_overrides() {
        let config = load(&base(&[
            ("MA3_LEGAL_OPERATOR_NAME", "Acme Ops"),
            ("MA3_CONTACT_EMAIL", "legal@acme.test"),
            ("MA3_LEGAL_EFFECTIVE_DATE", "2027-01-02"),
            ("MA3_LEGAL_DRAFT", "false"),
        ]))
        .expect("config");
        assert_eq!(config.legal_operator_name, "Acme Ops");
        assert_eq!(config.contact_email, "legal@acme.test");
        assert_eq!(config.legal_effective_date, "2027-01-02");
        assert!(!config.legal_draft);

        let app = config.app_config().expect("app config");
        assert_eq!(app.legal_operator_name, "Acme Ops");
        assert_eq!(app.contact_email, "legal@acme.test");
        assert_eq!(app.legal_effective_date, "2027-01-02");
        assert!(!app.legal_draft);
    }

    #[test]
    fn legal_draft_rejects_non_booleans() {
        assert!(load(&base(&[("MA3_LEGAL_DRAFT", "maybe")])).is_err());
    }

    #[test]
    fn secret_key_redaction_reports_presence() {
        let raw = "a".repeat(64);
        let config = load(&base(&[("MA3_SECRET_KEY", raw.as_str())])).expect("config");
        let redacted = config.redacted();
        assert_eq!(redacted["secret_key"], "<set>");
        assert!(!redacted.to_string().contains(&raw));
    }
    #[test]
    fn mail_defaults_to_log_and_accepts_resend_key() {
        let config = load(&base(&[])).expect("config");
        let mail = config.mail.expect("mail defaults");
        assert_eq!(mail.provider, "log");
        assert!(mail.api_key.is_empty());
        assert_eq!(mail.from, "ma3 <noreply@ma3.io>");

        let config = load(&base(&[
            ("MA3_MAIL_PROVIDER", "resend"),
            ("MA3_RESEND_API_KEY", "re_secret"),
            ("MA3_MAIL_FROM", "ma3 <noreply@example.com>"),
        ]))
        .expect("config");
        let mail = config.mail.as_ref().expect("mail");
        assert_eq!(mail.provider, "resend");
        assert_eq!(mail.api_key, "re_secret");
        let redacted = config.redacted();
        assert_eq!(redacted["mail"]["api_key"], "<set>");
        assert!(!redacted.to_string().contains("re_secret"));
    }

    #[test]
    fn resend_requires_a_key_and_provider_is_validated() {
        assert!(load(&base(&[("MA3_MAIL_PROVIDER", "resend")])).is_err());
        assert!(load(&base(&[("MA3_MAIL_PROVIDER", "smtp")])).is_err());
    }
}
