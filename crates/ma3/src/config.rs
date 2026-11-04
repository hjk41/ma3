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
#[derive(Debug, Clone)]
pub struct PaddleConfig {
    pub api_key: String,
    pub webhook_secret: String,
    pub env: String,
    pub price_ids: Option<String>,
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
    pub commons_enabled: bool,
    pub log_format_json: bool,
    pub authing: Option<AuthingConfig>,
    pub oidc: Option<OidcConfig>,
    pub embedding: Option<EmbeddingConfig>,
    pub paddle: Option<PaddleConfig>,
    pub mail: Option<MailConfig>,
}

impl Config {
    /// Load and validate configuration from the process environment.
    pub fn from_env() -> Result<Self> {
        let mode = match env_opt("MA3_MODE")? {
            Some(raw) => Mode::parse(&raw)?,
            None => Mode::Saas,
        };

        let database_url = env_opt("MA3_DATABASE_URL")?
            .or(env_opt("DATABASE_URL")?)
            .context("MA3_DATABASE_URL (or DATABASE_URL) is required")?;

        let public_base_url =
            env_opt("MA3_PUBLIC_BASE_URL")?.unwrap_or_else(|| "http://localhost:8000".to_string());
        url::Url::parse(&public_base_url).with_context(|| {
            format!("MA3_PUBLIC_BASE_URL is not a valid URL: {public_base_url}")
        })?;

        let secret_key = match env_opt("MA3_SECRET_KEY")? {
            Some(raw) => Some(SecretKey::parse(&raw)?),
            None => None,
        };

        let admin_user_ids = env_opt("MA3_ADMIN_USER_IDS")?
            .map(|raw| {
                raw.split(',')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();

        let bind = env_opt("MA3_BIND")?
            .unwrap_or_else(|| "127.0.0.1:8000".to_string())
            .parse::<SocketAddr>()
            .context("MA3_BIND must be a socket address like 127.0.0.1:8000")?;

        let worker_concurrency = match env_opt("MA3_WORKER_CONCURRENCY")? {
            Some(raw) => raw
                .parse::<usize>()
                .context("MA3_WORKER_CONCURRENCY must be a positive integer")?,
            None => 4,
        };
        if worker_concurrency == 0 {
            bail!("MA3_WORKER_CONCURRENCY must be greater than zero");
        }

        let commons_enabled = match env_opt("MA3_COMMONS_ENABLED")? {
            Some(raw) => parse_bool("MA3_COMMONS_ENABLED", &raw)?,
            None => mode == Mode::Saas,
        };

        let log_format_json = env_opt("MA3_LOG_FORMAT")?
            .map(|raw| raw.eq_ignore_ascii_case("json"))
            .unwrap_or(false);

        let authing = load_authing()?;
        let oidc = load_oidc()?;
        let embedding = load_embedding()?;
        let paddle = load_paddle()?;
        let mail = load_mail()?;

        Ok(Self {
            mode,
            database_url,
            public_base_url,
            secret_key,
            admin_user_ids,
            bind,
            worker_concurrency,
            commons_enabled,
            log_format_json,
            authing,
            oidc,
            embedding,
            paddle,
            mail,
        })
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
            "commons_enabled": self.commons_enabled,
            "log_format": if self.log_format_json { "json" } else { "pretty" },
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
                "webhook_secret": "<set>",
                "env": c.env,
                "price_ids": c.price_ids,
            })),
            "mail": self.mail.as_ref().map(|c| json!({
                "provider": c.provider,
                "api_key": "<set>",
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

fn load_authing() -> Result<Option<AuthingConfig>> {
    let Some(values) = required_group(
        "Authing",
        &[
            ("MA3_AUTHING_ISSUER", env_opt("MA3_AUTHING_ISSUER")?),
            ("MA3_AUTHING_CLIENT_ID", env_opt("MA3_AUTHING_CLIENT_ID")?),
            (
                "MA3_AUTHING_CLIENT_SECRET",
                env_opt("MA3_AUTHING_CLIENT_SECRET")?,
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

fn load_oidc() -> Result<Option<OidcConfig>> {
    let Some(values) = required_group(
        "OIDC",
        &[
            ("MA3_OIDC_ISSUER", env_opt("MA3_OIDC_ISSUER")?),
            ("MA3_OIDC_CLIENT_ID", env_opt("MA3_OIDC_CLIENT_ID")?),
            ("MA3_OIDC_CLIENT_SECRET", env_opt("MA3_OIDC_CLIENT_SECRET")?),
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

fn load_embedding() -> Result<Option<EmbeddingConfig>> {
    let dim = env_opt("MA3_EMBEDDING_DIM")?;
    let Some(values) = required_group(
        "embedding",
        &[
            ("MA3_EMBEDDING_BASE_URL", env_opt("MA3_EMBEDDING_BASE_URL")?),
            ("MA3_EMBEDDING_API_KEY", env_opt("MA3_EMBEDDING_API_KEY")?),
            ("MA3_EMBEDDING_MODEL", env_opt("MA3_EMBEDDING_MODEL")?),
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

fn load_paddle() -> Result<Option<PaddleConfig>> {
    let price_ids = env_opt("MA3_PADDLE_PRICE_IDS")?;
    let Some(values) = required_group(
        "Paddle",
        &[
            ("MA3_PADDLE_API_KEY", env_opt("MA3_PADDLE_API_KEY")?),
            (
                "MA3_PADDLE_WEBHOOK_SECRET",
                env_opt("MA3_PADDLE_WEBHOOK_SECRET")?,
            ),
            ("MA3_PADDLE_ENV", env_opt("MA3_PADDLE_ENV")?),
        ],
    )?
    else {
        return Ok(None);
    };

    Ok(Some(PaddleConfig {
        api_key: values[0].clone(),
        webhook_secret: values[1].clone(),
        env: values[2].clone(),
        price_ids,
    }))
}

fn load_mail() -> Result<Option<MailConfig>> {
    let Some(values) = required_group(
        "mail",
        &[
            ("MA3_MAIL_PROVIDER", env_opt("MA3_MAIL_PROVIDER")?),
            ("MA3_MAIL_API_KEY", env_opt("MA3_MAIL_API_KEY")?),
            ("MA3_MAIL_FROM", env_opt("MA3_MAIL_FROM")?),
        ],
    )?
    else {
        return Ok(None);
    };

    Ok(Some(MailConfig {
        provider: values[0].clone(),
        api_key: values[1].clone(),
        from: values[2].clone(),
    }))
}
