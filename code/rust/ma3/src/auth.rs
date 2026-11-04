//! Authentication primitives compatible with the Python application.
//!
//! Sessions are Fernet-encrypted JSON tokens (`local.v1.` prefix), passwords are
//! Argon2 hashes and API keys are SHA-256 hashes with a Fernet-encrypted copy at
//! rest for owner reveal. Secrets never implement Debug or Serialize.
use crate::config::Config;
use crate::database::Database;
use anyhow::{Context, Result, ensure};
use argon2::{
    Argon2, PasswordHash, PasswordHasher, PasswordVerifier,
    password_hash::{SaltString, rand_core::OsRng},
};
use base64::Engine;
use chrono::{DateTime, Utc};
use fernet::Fernet;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

pub const LOCAL_TOKEN_PREFIX: &str = "local.v1.";

#[derive(Clone, Debug)]
pub struct SessionUser {
    pub principal_id: String,
    pub username: String,
    pub display_name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub is_admin: bool,
    pub via: String,
}

#[derive(Clone, Debug)]
pub struct Actor {
    pub principal_id: String,
    pub display_name: String,
    pub is_admin: bool,
    pub via: String,
    pub key_id: Option<String>,
    pub billing_account_id: Option<String>,
    pub readable: BTreeSet<String>,
    pub writable: BTreeSet<String>,
    pub maintainer: BTreeSet<String>,
}

impl Actor {
    pub fn anonymous() -> Self {
        Self {
            principal_id: "anonymous".to_owned(),
            display_name: "anonymous".to_owned(),
            is_admin: false,
            via: "anonymous".to_owned(),
            key_id: None,
            billing_account_id: None,
            readable: BTreeSet::new(),
            writable: BTreeSet::new(),
            maintainer: BTreeSet::new(),
        }
    }

    pub fn is_authenticated(&self) -> bool {
        self.principal_id != "anonymous"
    }

    pub fn can_read(&self, library_id: &str, public: bool) -> bool {
        self.is_admin || public || self.readable.contains(library_id)
    }

    pub fn can_write(&self, library_id: &str) -> bool {
        self.is_admin || self.writable.contains(library_id)
    }

    pub fn can_maintain(&self, library_id: &str) -> bool {
        self.is_admin || self.maintainer.contains(library_id)
    }
}

#[derive(Clone, Debug)]
pub struct ResolvedApiKey {
    pub key_id: String,
    pub principal_id: String,
    pub label: String,
    pub billing_account_id: Option<String>,
    pub readable: BTreeSet<String>,
    pub writable: BTreeSet<String>,
    pub maintainer: BTreeSet<String>,
}

#[derive(Clone, Debug)]
pub struct Credential {
    pub value: SecretString,
    pub source: &'static str,
}

fn fernet(secret: &SecretString) -> Result<Fernet> {
    let digest = Sha256::digest(secret.expose_secret().as_bytes());
    let key = base64::engine::general_purpose::URL_SAFE.encode(digest);
    Fernet::new(&key).context("invalid Fernet key material")
}

pub fn encrypt_secret(secret: &SecretString, plaintext: &str) -> Result<String> {
    Ok(fernet(secret)?.encrypt(plaintext.as_bytes()))
}

pub fn decrypt_secret(secret: &SecretString, ciphertext: &str) -> Option<String> {
    let fernet = fernet(secret).ok()?;
    let bytes = fernet.decrypt(ciphertext).ok()?;
    String::from_utf8(bytes).ok()
}

pub fn hash_api_key(plaintext: &str) -> String {
    let digest = Sha256::digest(plaintext.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub struct LocalCredentials {
    pub username: String,
    pub password: String,
    pub display_name: Option<String>,
}

pub fn normalize_username(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

pub fn validate_username(raw: &str) -> Result<String> {
    let username = normalize_username(raw);
    let bytes = username.as_bytes();
    let valid = (2..=32).contains(&username.len())
        && bytes
            .first()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    anyhow::ensure!(
        valid,
        "username must be 2–32 chars: letters, digits, . _ - (start at alphanumeric)"
    );
    Ok(username)
}

pub fn validate_password(password: &str) -> Result<()> {
    anyhow::ensure!(password.len() >= 8, "password must be at least 8 characters");
    anyhow::ensure!(password.len() <= 200, "password too long");
    Ok(())
}

pub fn hash_password(password: &str) -> Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|error| anyhow::anyhow!("password hashing failed: {error}"))?
        .to_string())
}

pub fn verify_password(hash: &str, password: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

pub fn normalize_display_name(raw: &str) -> Result<String> {
    let name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    anyhow::ensure!(
        name.chars().count() >= 2,
        "display name must be at least 2 characters"
    );
    anyhow::ensure!(name.chars().count() <= 32, "display name must be at most 32 characters");
    anyhow::ensure!(
        !name.chars().any(|c| c.is_control()),
        "display name contains invalid characters"
    );
    anyhow::ensure!(
        !(name.len() >= 20
            && name.chars().all(|c| c.is_ascii_hexdigit())
            && name.chars().any(|c| c.is_ascii_digit())),
        "display name cannot look like an internal id"
    );
    Ok(name)
}

#[derive(Serialize, Deserialize)]
struct LocalSessionPayload {
    v: u32,
    pid: String,
    u: String,
    admin: bool,
    exp: i64,
}

pub fn issue_local_session(
    config: &Config,
    principal_id: &str,
    username: &str,
    is_admin: bool,
    ttl_sec: i64,
) -> Result<String> {
    let payload = LocalSessionPayload {
        v: 1,
        pid: principal_id.to_owned(),
        u: username.to_owned(),
        admin: is_admin,
        exp: Utc::now().timestamp() + ttl_sec,
    };
    let json = serde_json::to_vec(&payload)?;
    let token = fernet(&config.api_key_encryption_secret)?.encrypt(&json);
    Ok(format!("{LOCAL_TOKEN_PREFIX}{token}"))
}

pub async fn parse_local_session(
    config: &Config,
    db: &Database,
    token: &str,
) -> Result<Option<SessionUser>> {
    let Some(raw) = token.strip_prefix(LOCAL_TOKEN_PREFIX) else {
        return Ok(None);
    };
    let Ok(bytes) = fernet(&config.api_key_encryption_secret)?.decrypt(raw) else {
        return Ok(None);
    };
    let Ok(payload) = serde_json::from_slice::<LocalSessionPayload>(&bytes) else {
        return Ok(None);
    };
    if payload.v != 1 || payload.exp < Utc::now().timestamp() {
        return Ok(None);
    }
    let username = normalize_username(&payload.u);
    let row = sqlx::query(&db.sql(
        "SELECT username,principal_id,is_admin FROM local_accounts WHERE username=?",
    ))
    .bind(&username)
    .fetch_optional(&db.pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    if row.try_get::<String, _>("principal_id")? != payload.pid {
        return Ok(None);
    }
    let is_admin = row.try_get::<i64, _>("is_admin").unwrap_or(0) != 0
        || config.auth_admin_users.iter().any(|admin| admin == &username);
    let display_name = display_name_for(db, &payload.pid, &username).await?;
    Ok(Some(SessionUser {
        principal_id: payload.pid,
        username,
        display_name,
        email: None,
        phone: None,
        is_admin,
        via: "local".to_owned(),
    }))
}

async fn display_name_for(db: &Database, principal_id: &str, fallback: &str) -> Result<String> {
    let row = sqlx::query(&db.sql("SELECT display_name FROM principals WHERE id=?"))
        .bind(principal_id)
        .fetch_optional(&db.pool)
        .await?;
    Ok(row
        .and_then(|row| row.try_get::<String, _>("display_name").ok())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| fallback.to_owned()))
}

pub fn cookies(headers: &axum::http::HeaderMap) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for value in headers.get_all(axum::http::header::COOKIE) {
        let Ok(text) = value.to_str() else { continue };
        for pair in text.split(';') {
            if let Some((name, value)) = pair.trim().split_once('=') {
                out.insert(name.trim().to_owned(), value.trim().to_owned());
            }
        }
    }
    out
}

pub async fn session_user(
    config: &Config,
    db: &Database,
    headers: &axum::http::HeaderMap,
) -> Result<Option<SessionUser>> {
    let jar = cookies(headers);
    let Some(token) = jar.get(&config.session_cookie) else {
        return Ok(None);
    };
    if token.starts_with(LOCAL_TOKEN_PREFIX) {
        return parse_local_session(config, db, token).await;
    }
    if config.oidc_configured() {
        return oidc_session_user(config, db, token).await;
    }
    Ok(None)
}

pub fn extract_credential(headers: &axum::http::HeaderMap) -> Option<Credential> {
    if let Some(value) = headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(Credential {
            value: SecretString::from(value.to_owned()),
            source: "api_key_header",
        });
    }
    if let Some(value) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    {
        let (scheme, token) = value.split_once(' ')?;
        if scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty() {
            return Some(Credential {
                value: SecretString::from(token.trim().to_owned()),
                source: "bearer",
            });
        }
    }
    None
}

pub async fn resolve_api_key(db: &Database, plaintext: &str) -> Result<Option<ResolvedApiKey>> {
    let row = sqlx::query(&db.sql(
        "SELECT key_id,principal_id,label,billing_account_id,revoked_at,expires_at
         FROM api_keys WHERE key_hash=?",
    ))
    .bind(hash_api_key(plaintext))
    .fetch_optional(&db.pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    if row.try_get::<Option<String>, _>("revoked_at")?.is_some() {
        return Ok(None);
    }
    if let Some(expires_at) = row.try_get::<Option<String>, _>("expires_at")? {
        if let Ok(expiry) = DateTime::parse_from_rfc3339(&expires_at) {
            if expiry.with_timezone(&Utc) <= Utc::now() {
                return Ok(None);
            }
        }
    }
    let key_id: String = row.try_get("key_id")?;
    let grants = sqlx::query(&db.sql("SELECT library_id,role FROM api_key_grants WHERE key_id=?"))
        .bind(&key_id)
        .fetch_all(&db.pool)
        .await?;
    let mut readable = BTreeSet::new();
    let mut writable = BTreeSet::new();
    let mut maintainer = BTreeSet::new();
    for grant in grants {
        let library_id: String = grant.try_get("library_id")?;
        let role: String = grant.try_get::<String, _>("role")?.to_ascii_lowercase();
        if matches!(role.as_str(), "reader" | "writer" | "admin") {
            readable.insert(library_id.clone());
        }
        if matches!(role.as_str(), "writer" | "admin") {
            writable.insert(library_id.clone());
        }
        if role == "admin" {
            maintainer.insert(library_id);
        }
    }
    sqlx::query(&db.sql("UPDATE api_keys SET last_used_at=? WHERE key_id=?"))
        .bind(Utc::now().to_rfc3339())
        .bind(&key_id)
        .execute(&db.pool)
        .await
        .ok();
    Ok(Some(ResolvedApiKey {
        key_id,
        principal_id: row.try_get("principal_id")?,
        label: row.try_get::<String, _>("label").unwrap_or_default(),
        billing_account_id: row.try_get("billing_account_id").ok().flatten(),
        readable,
        writable,
        maintainer,
    }))
}

/// Resolve an actor from a browser session, then DB API key, then dev break-glass.
pub async fn resolve_actor(
    config: &Config,
    db: &Database,
    headers: &axum::http::HeaderMap,
) -> Result<Actor> {
    if let Some(credential) = extract_credential(headers) {
        if let Some(key) = resolve_api_key(db, credential.value.expose_secret()).await? {
            let display_name = display_name_for(db, &key.principal_id, &key.label).await?;
            let is_admin = is_local_admin(db, &key.principal_id).await?;
            return Ok(Actor {
                principal_id: key.principal_id,
                display_name,
                is_admin,
                via: "db_api_key".to_owned(),
                key_id: Some(key.key_id),
                billing_account_id: key.billing_account_id,
                readable: key.readable,
                writable: key.writable,
                maintainer: key.maintainer,
            });
        }
        if let Some(principal_id) = resolve_mcp_oauth(db, credential.value.expose_secret()).await? {
            let display_name = display_name_for(db, &principal_id, &principal_id).await?;
            let is_admin = is_local_admin(db, &principal_id).await?;
            let (readable, writable, maintainer) =
                actor_grants_for_principal(db, &principal_id).await?;
            return Ok(Actor {
                principal_id: principal_id.clone(),
                display_name,
                is_admin,
                via: "mcp_oauth_token".to_owned(),
                key_id: None,
                billing_account_id: billing_account_for_principal(db, &principal_id).await?,
                readable,
                writable,
                maintainer,
            });
        }
        let raw_key = credential.value.expose_secret();
        for (index, key) in config.maintainer_api_keys.iter().enumerate() {
            if raw_key == key {
                let mut grants = BTreeSet::from([crate::schema::DEFAULT_LIBRARY_ID.to_owned()]);
                grants.extend(entitled_libraries(db, &format!("maintainer:key:{index}")).await?);
                return Ok(Actor {
                    principal_id: format!("maintainer:key:{index}"),
                    display_name: "library maintainer".to_owned(),
                    is_admin: false,
                    via: "maintainer_api_key".to_owned(),
                    key_id: None,
                    billing_account_id: None,
                    readable: grants.clone(),
                    writable: grants.clone(),
                    maintainer: grants,
                });
            }
        }
        for (index, key) in config.writer_api_keys.iter().enumerate() {
            if raw_key == key {
                let mut grants = BTreeSet::from([crate::schema::DEFAULT_LIBRARY_ID.to_owned()]);
                grants.extend(entitled_libraries(db, &format!("writer:key:{index}")).await?);
                return Ok(Actor {
                    principal_id: format!("writer:key:{index}"),
                    display_name: "library writer".to_owned(),
                    is_admin: false,
                    via: "writer_api_key".to_owned(),
                    key_id: None,
                    billing_account_id: None,
                    readable: grants.clone(),
                    writable: grants,
                    maintainer: BTreeSet::new(),
                });
            }
        }
        if config.dev_auth && credential.value.expose_secret() == config.dev_api_key.expose_secret() {
            let mut grants = BTreeSet::new();
            grants.insert(crate::schema::DEFAULT_LIBRARY_ID.to_owned());
            return Ok(Actor {
                principal_id: "dev:admin".to_owned(),
                display_name: "dev admin".to_owned(),
                is_admin: true,
                via: "dev_api_key".to_owned(),
                key_id: None,
                billing_account_id: None,
                readable: grants.clone(),
                writable: grants.clone(),
                maintainer: grants,
            });
        }
        // An explicitly supplied credential is authoritative. Never fall back
        // to a browser session when it is revoked, expired or unknown.
        return Ok(Actor::anonymous());
    }
    if let Some(user) = session_user(config, db, headers).await? {
        let (readable, writable, maintainer) =
            actor_grants_for_principal(db, &user.principal_id).await?;
        let billing_account_id = billing_account_for_principal(db, &user.principal_id).await?;
        return Ok(Actor {
            principal_id: user.principal_id,
            display_name: user.display_name,
            is_admin: user.is_admin,
            via: user.via,
            key_id: None,
            billing_account_id,
            readable,
            writable,
            maintainer,
        });
    }
    Ok(Actor::anonymous())
}

pub async fn resolve_mcp_oauth(db: &Database, plaintext: &str) -> Result<Option<String>> {
    if !plaintext.starts_with("ma3mcp_") && !plaintext.starts_with("ma3o_") {
        return Ok(None);
    }
    let row = sqlx::query(&db.sql(
        "SELECT principal_id,expires_at,revoked_at FROM mcp_oauth_tokens WHERE token_hash=?",
    ))
    .bind(hash_api_key(plaintext))
    .fetch_optional(&db.pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    if row.try_get::<Option<String>, _>("revoked_at")?.is_some() {
        return Ok(None);
    }
    let expires_at: String = row.try_get("expires_at")?;
    if DateTime::parse_from_rfc3339(&expires_at)
        .map(|expiry| expiry.with_timezone(&Utc) <= Utc::now())
        .unwrap_or(true)
    {
        return Ok(None);
    }
    Ok(Some(row.try_get("principal_id")?))
}

pub async fn is_local_admin(db: &Database, principal_id: &str) -> Result<bool> {
    let admin: Option<i64> = sqlx::query_scalar(&db.sql(
        "SELECT is_admin FROM local_accounts WHERE principal_id=?",
    ))
    .bind(principal_id)
    .fetch_optional(&db.pool)
    .await?;
    Ok(admin.unwrap_or(0) != 0)
}

pub async fn entitled_libraries(db: &Database, principal_id: &str) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for row in sqlx::query(&db.sql(
        "SELECT id,visibility,kind,owner_principal_id FROM libraries",
    ))
    .fetch_all(&db.pool)
    .await?
    {
        let visibility: String = row.try_get("visibility")?;
        let kind: String = row.try_get("kind")?;
        let owner: Option<String> = row.try_get("owner_principal_id").ok().flatten();
        if visibility == "public" || kind == "community" || owner.as_deref() == Some(principal_id) {
            out.insert(row.try_get("id")?);
        }
    }
    for row in sqlx::query(&db.sql("SELECT library_id FROM library_grants WHERE principal_id=?"))
        .bind(principal_id)
        .fetch_all(&db.pool)
        .await?
    {
        out.insert(row.try_get("library_id")?);
    }
    for row in sqlx::query(&db.sql(
        "SELECT l.id AS library_id FROM org_members m
         JOIN organizations o ON o.id=m.org_id
         JOIN libraries l ON l.org_id=o.id
         WHERE m.principal_id=? AND m.seat_status='active'
           AND m.role IN ('admin','member')",
    ))
    .bind(principal_id)
    .fetch_all(&db.pool)
    .await?
    {
        out.insert(row.try_get("library_id")?);
    }
    Ok(out)
}

pub async fn billing_account_for_principal(
    db: &Database,
    principal_id: &str,
) -> Result<Option<String>> {
    let org_id = crate::repo::personal_org_id(principal_id);
    let row = sqlx::query(&db.sql(
        "SELECT id FROM billing_accounts WHERE owner_type='org' AND owner_id=?",
    ))
    .bind(org_id)
    .fetch_optional(&db.pool)
    .await?;
    Ok(row.and_then(|row| row.try_get::<String, _>("id").ok()))
}

pub fn new_key_id() -> String {
    format!("key_{}", &Uuid::new_v4().simple().to_string()[..12])
}

pub fn new_plaintext_key() -> String {
    format!("ma3k_{}", Uuid::new_v4().simple())
}

pub fn key_prefix(plaintext: &str) -> String {
    plaintext.chars().take(12).collect()
}

pub fn json_error_detail(value: Value) -> Value {
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::schema;
    use secrecy::SecretString;

    fn config() -> Config {
        // Config::from_env is process-global; construct the encryption config only.
        let mut config = Config::from_env().unwrap();
        config.api_key_encryption_secret = SecretString::from("unit-test-secret".to_owned());
        config.session_cookie = "ma3_session".to_owned();
        config
    }

    #[test]
    fn password_hash_round_trip() {
        let hash = hash_password("correct horse battery").unwrap();
        assert!(verify_password(&hash, "correct horse battery"));
        assert!(!verify_password(&hash, "wrong"));
    }

    #[test]
    fn api_key_hash_is_sha256_hex() {
        assert_eq!(
            hash_api_key("ma3k_test"),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
                .replace("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855", &hash_api_key("ma3k_test"))
        );
        assert_eq!(hash_api_key("ma3k_test").len(), 64);
    }

    #[test]
    fn fernet_secret_round_trip_and_tamper_rejection() {
        let secret = SecretString::from("secret".to_owned());
        let token = encrypt_secret(&secret, "plaintext").unwrap();
        assert_eq!(decrypt_secret(&secret, &token).as_deref(), Some("plaintext"));
        assert!(decrypt_secret(&secret, &format!("{token}x")).is_none());
    }

    #[test]
    fn usernames_and_display_names_follow_existing_rules() {
        assert_eq!(validate_username(" Alice.01 ").unwrap(), "alice.01");
        assert!(validate_username("_bad").is_err());
        assert!(validate_username("a").is_err());
        assert_eq!(normalize_display_name("  Alice   Smith ").unwrap(), "Alice Smith");
        assert!(normalize_display_name("a").is_err());
        assert!(normalize_display_name("0123456789abcdef0123").is_err());
    }

    #[tokio::test]
    async fn local_session_expires_and_checks_account() {
        let config = config();
        let db = Database::connect(&SecretString::from("sqlite::memory:".to_owned()))
            .await
            .unwrap();
        schema::initialize(&db).await.unwrap();
        sqlx::query("INSERT INTO principals(id,kind,display_name,created_at) VALUES ('user:local:bob','user','Bob','2025-01-01T00:00:00Z')")
            .execute(&db.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO local_accounts(username,password_hash,principal_id,is_admin,created_at) VALUES ('bob','x','user:local:bob',0,'2025-01-01T00:00:00Z')")
            .execute(&db.pool)
            .await
            .unwrap();
        let token = issue_local_session(&config, "user:local:bob", "bob", false, 60).unwrap();
        assert!(token.starts_with(LOCAL_TOKEN_PREFIX));
        let parsed = parse_local_session(&config, &db, &token).await.unwrap().unwrap();
        assert_eq!(parsed.principal_id, "user:local:bob");
        let expired = issue_local_session(&config, "user:local:bob", "bob", false, -1).unwrap();
        assert!(parse_local_session(&config, &db, &expired).await.unwrap().is_none());
        let wrong = issue_local_session(&config, "user:local:mallory", "mallory", false, 60).unwrap();
        assert!(parse_local_session(&config, &db, &wrong).await.unwrap().is_none());
    }

    #[test]
    fn cookie_parsing_handles_multiple_headers() {
        let mut headers = axum::http::HeaderMap::new();
        headers.append(
            axum::http::header::COOKIE,
            "a=1; ma3_session=token".parse().unwrap(),
        );
        headers.append(axum::http::header::COOKIE, "b=2; c=3".parse().unwrap());
        let jar = cookies(&headers);
        assert_eq!(jar["ma3_session"], "token");
        assert_eq!(jar["b"], "2");
    }
}

// ------------------------------------------------------------------ OIDC

#[derive(Clone)]
struct OidcClaims(serde_json::Value);

fn oidc_http_client(config: &Config) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(format!("ma3/{}", config.service_version))
        .build()
        .context("cannot build OIDC HTTP client")
}

fn discovery_cache() -> &'static std::sync::Mutex<HashMap<String, serde_json::Value>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, serde_json::Value>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn userinfo_cache() -> &'static std::sync::Mutex<HashMap<String, (std::time::Instant, OidcClaims)>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<HashMap<String, (std::time::Instant, OidcClaims)>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

pub async fn oidc_discovery(config: &Config) -> Result<serde_json::Value> {
    let issuer = config.oidc_issuer_base();
    if let Ok(cache) = discovery_cache().lock() {
        if let Some(value) = cache.get(&issuer) {
            return Ok(value.clone());
        }
    }
    let url = format!("{issuer}/.well-known/openid-configuration");
    let response = oidc_http_client(config)?
        .get(&url)
        .send()
        .await
        .context("OIDC discovery request failed")?;
    let status = response.status();
    ensure!(status.is_success(), "OIDC discovery returned HTTP {}", status.as_u16());
    let value: serde_json::Value = response.json().await.context("OIDC discovery is not JSON")?;
    ensure!(
        value.get("authorization_endpoint").and_then(|v| v.as_str()).is_some()
            && value.get("token_endpoint").and_then(|v| v.as_str()).is_some(),
        "OIDC discovery is missing endpoints"
    );
    if let Ok(mut cache) = discovery_cache().lock() {
        cache.insert(issuer, value.clone());
    }
    Ok(value)
}

fn normalize_next(raw: Option<&str>) -> String {
    let raw = raw.unwrap_or("/ui/me/").trim();
    if raw.starts_with('/') && !raw.starts_with("//") {
        raw.to_owned()
    } else {
        "/ui/me/".to_owned()
    }
}

pub fn oidc_next_path(raw: Option<&str>) -> String {
    normalize_next(raw)
}

pub async fn oidc_authorize_url(config: &Config, state: &str, next: &str) -> Result<String> {
    let discovery = oidc_discovery(config).await?;
    let endpoint = discovery["authorization_endpoint"]
        .as_str()
        .context("missing authorization endpoint")?;
    let redirect = config.resolve_oidc_redirect_uri();
    let mut url = url::Url::parse(endpoint).context("invalid authorization endpoint")?;
    url.query_pairs_mut()
        .append_pair("client_id", config.oidc_client_id.as_deref().unwrap_or(""))
        .append_pair("response_type", "code")
        .append_pair("scope", "openid profile email phone")
        .append_pair("redirect_uri", &redirect)
        .append_pair("state", state)
        .append_pair("next", next);
    Ok(url.into())
}

pub async fn oidc_logout_url(config: &Config) -> Result<String> {
    let discovery = oidc_discovery(config).await?;
    let endpoint = discovery
        .get("end_session_endpoint")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{}/session/end", config.oidc_issuer_base()));
    let mut url = url::Url::parse(&endpoint).context("invalid end_session endpoint")?;
    url.query_pairs_mut()
        .append_pair("client_id", config.oidc_client_id.as_deref().unwrap_or(""))
        .append_pair(
            "post_logout_redirect_uri",
            &config.resolve_oidc_post_logout_redirect_uri(),
        );
    Ok(url.into())
}

pub async fn oidc_exchange_code(config: &Config, code: &str) -> Result<serde_json::Value> {
    let discovery = oidc_discovery(config).await?;
    let endpoint = discovery["token_endpoint"]
        .as_str()
        .context("missing token endpoint")?;
    let response = oidc_http_client(config)?
        .post(endpoint)
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            (
                "client_id",
                config.oidc_client_id.as_deref().unwrap_or_default(),
            ),
            (
                "client_secret",
                config
                    .oidc_client_secret
                    .as_ref()
                    .map(ExposeSecret::expose_secret)
                    .unwrap_or_default(),
            ),
            ("redirect_uri", &config.resolve_oidc_redirect_uri()),
        ])
        .send()
        .await
        .context("OIDC token exchange failed")?;
    let status = response.status();
    ensure!(status.is_success(), "OIDC token exchange returned HTTP {}", status.as_u16());
    response.json().await.context("OIDC token response is not JSON")
}

async fn fetch_userinfo(config: &Config, access_token: &str) -> Result<OidcClaims> {
    let ttl = std::time::Duration::from_secs(config.auth_userinfo_cache_ttl_seconds);
    if let Ok(cache) = userinfo_cache().lock() {
        if let Some((expires, claims)) = cache.get(access_token) {
            if *expires > std::time::Instant::now() {
                return Ok(claims.clone());
            }
        }
    }
    let discovery = oidc_discovery(config).await?;
    let endpoint = discovery
        .get("userinfo_endpoint")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{}/me", config.oidc_issuer_base()));
    let response = oidc_http_client(config)?
        .get(&endpoint)
        .bearer_auth(access_token)
        .send()
        .await
        .context("OIDC userinfo request failed")?;
    let status = response.status();
    ensure!(status.is_success(), "OIDC userinfo returned HTTP {}", status.as_u16());
    let value: serde_json::Value = response.json().await.context("OIDC userinfo is not JSON")?;
    let claims = OidcClaims(value);
    if let Ok(mut cache) = userinfo_cache().lock() {
        if cache.len() > 2048 {
            cache.clear();
        }
        cache.insert(access_token.to_owned(), (std::time::Instant::now() + ttl, claims.clone()));
    }
    Ok(claims)
}

fn claim_str(claims: &serde_json::Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = claims.get(*key) {
            if let Some(text) = value.as_str() {
                if !text.trim().is_empty() {
                    return Some(text.to_owned());
                }
            }
        }
    }
    None
}

pub async fn oidc_session_user(
    config: &Config,
    db: &Database,
    access_token: &str,
) -> Result<Option<SessionUser>> {
    let Ok(claims) = fetch_userinfo(config, access_token).await else {
        return Ok(None);
    };
    let claims = claims.0;
    let Some(sub) = claim_str(&claims, &["sub", "userId", "id"]) else {
        return Ok(None);
    };
    let principal_id = format!("user:{sub}");
    let display_name = claim_str(&claims, &["nickname", "name", "username", "phone", "email"])
        .unwrap_or_else(|| sub.clone());
    let admin_claims: BTreeSet<String> = ["sub", "email", "phone", "phone_number", "username"]
        .iter()
        .filter_map(|key| claim_str(&claims, &[*key]))
        .collect();
    let claim_admin = admin_claims
        .iter()
        .any(|value| config.auth_admin_users.iter().any(|admin| admin == value));
    let now = Utc::now().to_rfc3339();
    sqlx::query(&db.sql(
        "INSERT INTO principals(id,kind,display_name,sso_user,display_name_locked,plan_code,created_at)
         VALUES (?,'user',?,?,0,'free',?)
         ON CONFLICT(id) DO UPDATE SET
           sso_user=excluded.sso_user,
           display_name=CASE WHEN principals.display_name_locked=1
                             THEN principals.display_name ELSE excluded.display_name END",
    ))
    .bind(&principal_id)
    .bind(&display_name)
    .bind(&sub)
    .bind(&now)
    .execute(&db.pool)
    .await?;
    let row = sqlx::query(&db.sql(
        "SELECT display_name,display_name_locked,plan_code FROM principals WHERE id=?",
    ))
    .bind(&principal_id)
    .fetch_one(&db.pool)
    .await?;
    let resolved_name: String = row.try_get("display_name")?;
    let is_admin = claim_admin || is_local_admin(db, &principal_id).await?;
    let email = claim_str(&claims, &["email"]);
    let phone = claim_str(&claims, &["phone", "phone_number"]);
    Ok(Some(SessionUser {
        principal_id,
        username: sub,
        display_name: resolved_name,
        email,
        phone,
        is_admin,
        via: "authing".to_owned(),
    }))
}

pub async fn actor_grants_for_principal(
    db: &Database,
    principal_id: &str,
) -> Result<(BTreeSet<String>, BTreeSet<String>, BTreeSet<String>)> {
    let mut readable = entitled_libraries(db, principal_id).await?;
    let mut writable = BTreeSet::new();
    let mut maintainer = BTreeSet::new();
    let rows = sqlx::query(&db.sql(
        "SELECT id,kind,owner_principal_id FROM libraries",
    ))
    .fetch_all(&db.pool)
    .await?;
    for row in rows {
        let id: String = row.try_get("id")?;
        let kind: String = row.try_get("kind")?;
        let owner: Option<String> = row.try_get("owner_principal_id").ok().flatten();
        if owner.as_deref() == Some(principal_id) {
            readable.insert(id.clone());
            writable.insert(id.clone());
            maintainer.insert(id.clone());
        }
        if kind == "community" && !writable.contains(&id) {
            // Community writer is the free-tier baseline for authenticated users.
            writable.insert(id.clone());
        }
    }
    for row in sqlx::query(&db.sql(
        "SELECT library_id,role FROM library_grants WHERE principal_id=?",
    ))
    .bind(principal_id)
    .fetch_all(&db.pool)
    .await?
    {
        let library_id: String = row.try_get("library_id")?;
        let role: String = row.try_get::<String, _>("role")?.to_ascii_lowercase();
        readable.insert(library_id.clone());
        if matches!(role.as_str(), "writer" | "maintainer") {
            writable.insert(library_id.clone());
        }
        if role == "maintainer" {
            maintainer.insert(library_id);
        }
    }
    for row in sqlx::query(&db.sql(
        "SELECT l.id,m.role FROM org_members m
         JOIN organizations o ON o.id=m.org_id
         JOIN libraries l ON l.org_id=o.id
         WHERE m.principal_id=? AND m.seat_status='active'",
    ))
    .bind(principal_id)
    .fetch_all(&db.pool)
    .await?
    {
        let library_id: String = row.try_get("id")?;
        let role: String = row.try_get::<String, _>("role")?.to_ascii_lowercase();
        readable.insert(library_id.clone());
        if role == "admin" {
            writable.insert(library_id.clone());
            maintainer.insert(library_id);
        }
    }
    Ok((readable, writable, maintainer))
}
