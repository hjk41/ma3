//! Domain persistence shared by HTTP, MCP and background jobs.
use crate::auth::{self, Actor};
use crate::config::Config;
use crate::database::Database;
use crate::embedding::{EmbeddingClient, cosine_similarity, deserialize_f32_le};
use crate::ranking::{RankInput, rank};
use anyhow::Result;
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use uuid::Uuid;

pub fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", &Uuid::new_v4().simple().to_string()[..12])
}

fn sha12(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    let mut out = String::with_capacity(12);
    for byte in &digest[..6] {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub fn personal_org_id(principal_id: &str) -> String {
    format!("org_personal_{}", sha12(principal_id))
}

pub fn personal_library_id(principal_id: &str) -> String {
    format!("lib_personal_{}", sha12(principal_id))
}

pub async fn get_principal_display_name(db: &Database, principal_id: &str) -> Option<String> {
    sqlx::query_scalar(&db.sql("SELECT display_name FROM principals WHERE id=?"))
        .bind(principal_id)
        .fetch_optional(&db.pool)
        .await
        .ok()
        .flatten()
}

pub async fn display_name_locked(db: &Database, principal_id: &str) -> Result<bool> {
    let locked: Option<i64> = sqlx::query_scalar(&db.sql(
        "SELECT display_name_locked FROM principals WHERE id=?",
    ))
    .bind(principal_id)
    .fetch_optional(&db.pool)
    .await?;
    Ok(locked.unwrap_or(0) != 0)
}

pub async fn principal_plan_code(db: &Database, principal_id: &str) -> String {
    sqlx::query_scalar::<_, String>(&db.sql(
        "SELECT plan_code FROM principals WHERE id=?",
    ))
    .bind(principal_id)
    .fetch_optional(&db.pool)
    .await
    .ok()
    .flatten()
    .unwrap_or_else(|| "free".to_owned())
}

pub async fn ensure_personal_org(
    db: &Database,
    principal_id: &str,
    display_name: &str,
) -> Result<String> {
    let org_id = personal_org_id(principal_id);
    let now = Utc::now().to_rfc3339();
    sqlx::query(&db.sql(
        "INSERT INTO organizations(id,name,kind,owner_principal_id)
         VALUES (?,?,'personal',?) ON CONFLICT(id) DO NOTHING",
    ))
    .bind(&org_id)
    .bind(format!("{display_name} 的个人账户"))
    .bind(principal_id)
    .execute(&db.pool)
    .await?;
    sqlx::query(&db.sql(
        "INSERT INTO org_members(org_id,principal_id,role,seat_status,joined_at)
         VALUES (?,?,'admin','active',?) ON CONFLICT(org_id,principal_id) DO UPDATE SET
           role='admin', seat_status='active'",
    ))
    .bind(&org_id)
    .bind(principal_id)
    .bind(&now)
    .execute(&db.pool)
    .await?;
    let plan = if principal_plan_code(db, principal_id).await == "pro" {
        "pro"
    } else {
        "free"
    };
    ensure_org_billing_account(db, &org_id, plan).await?;
    ensure_personal_library(db, principal_id, display_name, Some(&org_id)).await?;
    Ok(org_id)
}

pub async fn ensure_personal_library(
    db: &Database,
    principal_id: &str,
    display_name: &str,
    org_id: Option<&str>,
) -> Result<Value> {
    let library_id = personal_library_id(principal_id);
    let target_org = org_id
        .map(str::to_owned)
        .unwrap_or_else(|| personal_org_id(principal_id));
    let name = format!("{display_name} 的个人库");
    sqlx::query(&db.sql(
        "INSERT INTO libraries(id,org_id,name,visibility,kind,owner_principal_id)
         VALUES (?,?,?,'private','personal',?) ON CONFLICT(id) DO NOTHING",
    ))
    .bind(&library_id)
    .bind(&target_org)
    .bind(&name)
    .bind(principal_id)
    .execute(&db.pool)
    .await?;
    sqlx::query(&db.sql(
        "UPDATE libraries SET name=?, org_id=? WHERE id=? AND kind='personal'",
    ))
    .bind(&name)
    .bind(&target_org)
    .bind(&library_id)
    .execute(&db.pool)
    .await?;
    Ok(json!({
        "library_id": library_id,
        "name": name,
        "visibility": "private",
        "kind": "personal",
        "org_id": target_org,
        "owner_principal_id": principal_id,
    }))
}

pub async fn ensure_org_billing_account(db: &Database, org_id: &str, plan_code: &str) -> Result<String> {
    let row = sqlx::query(&db.sql(
        "SELECT id FROM billing_accounts WHERE owner_type='org' AND owner_id=?",
    ))
    .bind(org_id)
    .fetch_optional(&db.pool)
    .await?;
    if let Some(row) = row {
        return Ok(row.try_get("id")?);
    }
    let id = new_id("ba");
    let now = Utc::now();
    let period_end = now + Duration::days(30);
    sqlx::query(&db.sql(
        "INSERT INTO billing_accounts
         (id,owner_type,owner_id,plan_code,status,current_period_start,current_period_end,created_at)
         VALUES (?,'org',?,?,'active',?,?,?)",
    ))
    .bind(&id)
    .bind(org_id)
    .bind(plan_code)
    .bind(now.to_rfc3339())
    .bind(period_end.to_rfc3339())
    .bind(now.to_rfc3339())
    .execute(&db.pool)
    .await?;
    sqlx::query(&db.sql("UPDATE organizations SET billing_account_id=? WHERE id=?"))
        .bind(&id)
        .bind(org_id)
        .execute(&db.pool)
        .await?;
    Ok(id)
}

pub async fn billing_account_plan(db: &Database, billing_account_id: &str) -> Option<String> {
    sqlx::query_scalar(&db.sql("SELECT plan_code FROM billing_accounts WHERE id=?"))
        .bind(billing_account_id)
        .fetch_optional(&db.pool)
        .await
        .ok()
        .flatten()
}

/// Runtime authority: billing account plan + principals projection + overrides.
pub async fn effective_rpm(
    db: &Database,
    config: &Config,
    principal_id: &str,
    billing_account_id: Option<&str>,
) -> Result<u32> {
    let ba = billing_account_id
        .map(str::to_owned)
        .or_else(|| None);
    let plan_code = if let Some(ba) = ba.as_deref() {
        match billing_account_plan(db, ba).await {
            Some(plan) => plan,
            None => principal_plan_code(db, principal_id).await,
        }
    } else {
        principal_plan_code(db, principal_id).await
    };
    let base: Option<i64> = sqlx::query_scalar(&db.sql("SELECT rpm FROM plans WHERE code=?"))
        .bind(&plan_code)
        .fetch_optional(&db.pool)
        .await?;
    let mut rpm = base.unwrap_or_else(|| config.plan_rpm_for(&plan_code) as i64).max(1) as u32;
    if let Some(ba) = ba.as_deref() {
        let now = Utc::now().to_rfc3339();
        for key in ["rpm", "requests_per_minute"] {
            let override_value: Option<i64> = sqlx::query_scalar(&db.sql(
                "SELECT value FROM quota_overrides
                 WHERE billing_account_id=? AND quota_key=?
                   AND (expires_at IS NULL OR expires_at>?)",
            ))
            .bind(ba)
            .bind(key)
            .bind(&now)
            .fetch_optional(&db.pool)
            .await?;
            if let Some(value) = override_value {
                if value > 0 {
                    rpm = value as u32;
                }
            }
        }
    }
    Ok(rpm.min(100_000) as u32)
}

// ---------------------------------------------------------------- local auth

pub async fn count_local_accounts(db: &Database) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT COUNT(*) FROM local_accounts")
        .fetch_one(&db.pool)
        .await?)
}

pub async fn get_local_account(db: &Database, username: &str) -> Result<Option<Value>> {
    let row = sqlx::query(&db.sql(
        "SELECT username,password_hash,principal_id,is_admin,created_at FROM local_accounts WHERE username=?",
    ))
    .bind(username)
    .fetch_optional(&db.pool)
    .await?;
    Ok(row.map(|row| {
        json!({
            "username": row.try_get::<String,_>("username").unwrap_or_default(),
            "password_hash": row.try_get::<String,_>("password_hash").unwrap_or_default(),
            "principal_id": row.try_get::<String,_>("principal_id").unwrap_or_default(),
            "is_admin": row.try_get::<i64,_>("is_admin").unwrap_or(0) != 0,
            "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
        })
    }))
}

pub async fn get_local_account_by_principal(
    db: &Database,
    principal_id: &str,
) -> Result<Option<Value>> {
    let row = sqlx::query(&db.sql(
        "SELECT username,password_hash,principal_id,is_admin,created_at FROM local_accounts WHERE principal_id=?",
    ))
    .bind(principal_id)
    .fetch_optional(&db.pool)
    .await?;
    Ok(row.map(|row| {
        json!({
            "username": row.try_get::<String,_>("username").unwrap_or_default(),
            "principal_id": row.try_get::<String,_>("principal_id").unwrap_or_default(),
            "is_admin": row.try_get::<i64,_>("is_admin").unwrap_or(0) != 0,
            "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
        })
    }))
}

pub async fn list_local_accounts(db: &Database, limit: i64) -> Result<Vec<Value>> {
    let rows = sqlx::query(&db.sql(
        "SELECT username,principal_id,is_admin,created_at FROM local_accounts
         ORDER BY created_at LIMIT ?",
    ))
    .bind(limit)
    .fetch_all(&db.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            json!({
                "username": row.try_get::<String,_>("username").unwrap_or_default(),
                "principal_id": row.try_get::<String,_>("principal_id").unwrap_or_default(),
                "is_admin": row.try_get::<i64,_>("is_admin").unwrap_or(0) != 0,
                "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
            })
        })
        .collect())
}

pub async fn set_local_admin(db: &Database, username: &str, is_admin: bool) -> Result<bool> {
    let result = sqlx::query(&db.sql("UPDATE local_accounts SET is_admin=? WHERE username=?"))
        .bind(if is_admin { 1 } else { 0 })
        .bind(username)
        .execute(&db.pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

// ------------------------------------------------------------------- setup

pub async fn is_registration_open(db: &Database, config: &Config) -> Result<bool> {
    if count_local_accounts(db).await? == 0 {
        return Ok(true);
    }
    if let Some(value) = crate::schema::get_setting(db, "local_registration_open").await? {
        return Ok(matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ));
    }
    Ok(config.local_auth_open_registration)
}

pub async fn registration_ack(db: &Database) -> Result<Option<String>> {
    crate::schema::get_setting(db, "setup_registration_ack").await
}

pub async fn setup_complete(db: &Database, config: &Config) -> Result<bool> {
    if !config.local_auth {
        return Ok(true);
    }
    Ok(crate::schema::get_setting(db, "setup_complete").await?.as_deref() == Some("1"))
}

pub async fn admin_has_non_bootstrap_key(db: &Database, config: &Config) -> Result<bool> {
    let rows = sqlx::query(&db.sql(
        "SELECT a.principal_id, k.key_id FROM local_accounts a
         JOIN api_keys k ON k.principal_id=a.principal_id
         WHERE a.is_admin=1 AND k.revoked_at IS NULL",
    ))
    .fetch_all(&db.pool)
    .await?;
    Ok(rows.into_iter().any(|row| {
        row.try_get::<String, _>("principal_id").ok().as_deref()
            != Some(config.bootstrap_principal_id.as_str())
            || row.try_get::<String, _>("key_id").ok().as_deref()
                != Some("key_selfhost_bootstrap")
    }))
}

pub async fn registration_policy_handled(db: &Database, config: &Config) -> Result<bool> {
    if !is_registration_open(db, config).await? {
        return Ok(true);
    }
    Ok(registration_ack(db).await?.as_deref() == Some("keep_open"))
}

pub async fn checklist_status(db: &Database, config: &Config) -> Result<Value> {
    let accounts = count_local_accounts(db).await? >= 1;
    let has_key = admin_has_non_bootstrap_key(db, config).await?;
    let registration_open = is_registration_open(db, config).await?;
    let ack = registration_ack(db).await?;
    let handled = registration_policy_handled(db, config).await?;
    let complete = setup_complete(db, config).await?;
    let state = if !config.local_auth {
        "steady"
    } else if !accounts {
        "needs_owner"
    } else if !complete {
        "guided_ramp"
    } else {
        "steady"
    };
    Ok(json!({
        "state": state,
        "admin_exists": accounts,
        "has_admin_key": has_key,
        "registration_open": registration_open,
        "registration_ack": ack,
        "registration_handled": handled,
        "checklist_ready": has_key && handled,
        "setup_complete": complete,
    }))
}

// --------------------------------------------------------------------- keys

async fn resolve_key_grants_for_principal(
    db: &Database,
    config: &Config,
    principal_id: &str,
    personal_library: &str,
    grants: Vec<(String, String)>,
) -> Result<Vec<(String, String)>> {
    let paid = config
        .paid_principal_ids
        .iter()
        .any(|id| id == principal_id)
        || principal_plan_code(db, principal_id).await == "pro";
    let mut personal_role: Option<String> = None;
    let mut community_role: Option<String> = None;
    for (library_id, role) in grants {
        let role = role.trim().to_ascii_lowercase();
        if !matches!(role.as_str(), "reader" | "writer") {
            anyhow::bail!("invalid role for {library_id}");
        }
        if library_id == personal_library {
            personal_role = Some(role);
        } else if library_id == crate::schema::DEFAULT_LIBRARY_ID {
            community_role = Some(role);
        } else {
            anyhow::bail!("unsupported library_id {library_id}");
        }
    }
    if !paid && community_role.as_deref() != Some("writer") {
        anyhow::bail!(
            "free tier requires Community Library writer grant; upgrade to customize"
        );
    }
    let mut resolved = Vec::new();
    if let Some(role) = personal_role {
        resolved.push((personal_library.to_owned(), role));
    }
    if let Some(role) = community_role {
        resolved.push((crate::schema::DEFAULT_LIBRARY_ID.to_owned(), role));
    }
    anyhow::ensure!(
        !resolved.is_empty(),
        "at least one library grant is required"
    );
    Ok(resolved)
}

pub async fn create_api_key(
    db: &Database,
    config: &Config,
    principal_id: &str,
    display_name: &str,
    label: &str,
    grants: Option<Vec<(String, String)>>,
) -> Result<Value> {
    let personal = ensure_personal_library(db, principal_id, display_name, None).await?;
    let personal_library = personal["library_id"].as_str().unwrap_or_default().to_owned();
    let paid = config
        .paid_principal_ids
        .iter()
        .any(|id| id == principal_id)
        || principal_plan_code(db, principal_id).await == "pro";
    let plan = if paid { "pro" } else { "free" };
    let grants = match grants {
        None => vec![
            (personal_library.clone(), "writer".to_owned()),
            (crate::schema::DEFAULT_LIBRARY_ID.to_owned(), "writer".to_owned()),
        ],
        Some(grants) => {
            resolve_key_grants_for_principal(
                db,
                config,
                principal_id,
                &personal_library,
                grants,
            )
            .await?
        }
    };
    let active: i64 = sqlx::query_scalar(&db.sql(
        "SELECT COUNT(*) FROM api_keys WHERE principal_id=? AND revoked_at IS NULL",
    ))
    .bind(principal_id)
    .fetch_one(&db.pool)
    .await?;
    anyhow::ensure!(
        active < config.max_keys_per_principal as i64,
        "active key limit reached; delete an old key first"
    );
    let plaintext = auth::new_plaintext_key();
    let key_id = auth::new_key_id();
    let billing_account_id =
        ensure_org_billing_account(db, &personal_org_id(principal_id), &plan).await?;
    let mut tx = db.pool.begin().await?;
    sqlx::query(&db.sql(
        "INSERT INTO api_keys
         (key_id,key_hash,key_prefix,key_ciphertext,principal_id,label,created_at,created_by,billing_account_id)
         VALUES (?,?,?,?,?,?,?,?,?)",
    ))
    .bind(&key_id)
    .bind(auth::hash_api_key(&plaintext))
    .bind(auth::key_prefix(&plaintext))
    .bind(auth::encrypt_secret(&config.api_key_encryption_secret, &plaintext)?)
    .bind(principal_id)
    .bind(normalize_key_label(label))
    .bind(Utc::now().to_rfc3339())
    .bind(principal_id)
    .bind(&billing_account_id)
    .execute(&mut *tx)
    .await?;
    for (library_id, role) in &grants {
        sqlx::query(&db.sql(
            "INSERT INTO api_key_grants(key_id,library_id,role) VALUES (?,?,?)",
        ))
        .bind(&key_id)
        .bind(library_id)
        .bind(role)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(json!({
        "key_id": key_id,
        "key_prefix": auth::key_prefix(&plaintext),
        "label": normalize_key_label(label),
        "plaintext_key": plaintext,
        "grants": grants.into_iter().map(|(library_id, role)| json!({"library_id": library_id, "role": role})).collect::<Vec<_>>(),
        "billing_account_id": billing_account_id,
        "personal_library": personal,
    }))
}

pub fn normalize_key_label(label: &str) -> String {
    let text = label.trim().replace(['\n', '\r'], " ");
    if text.is_empty() {
        "agent-key".to_owned()
    } else {
        text.chars().take(120).collect()
    }
}

pub async fn public_key(db: &Database, config: &Config, key_id: &str) -> Result<Option<Value>> {
    let row = sqlx::query(&db.sql(
        "SELECT key_id,key_prefix,key_ciphertext,label,created_at,last_used_at,expires_at,billing_account_id
         FROM api_keys WHERE key_id=? AND revoked_at IS NULL",
    ))
    .bind(key_id)
    .fetch_optional(&db.pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let ciphertext: Option<String> = row.try_get("key_ciphertext").ok().flatten();
    let plaintext = ciphertext
        .as_deref()
        .and_then(|value| auth::decrypt_secret(&config.api_key_encryption_secret, value));
    let grants = key_grants(db, key_id).await?;
    Ok(Some(json!({
        "key_id": row.try_get::<String,_>("key_id")?,
        "key_prefix": row.try_get::<Option<String>,_>("key_prefix").ok().flatten(),
        "label": row.try_get::<String,_>("label").unwrap_or_default(),
        "grants": grants,
        "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
        "last_used_at": row.try_get::<Option<String>,_>("last_used_at").ok().flatten(),
        "expires_at": row.try_get::<Option<String>,_>("expires_at").ok().flatten(),
        "plaintext_key": plaintext,
        "billing_account_id": row.try_get::<Option<String>,_>("billing_account_id").ok().flatten(),
    })))
}

pub async fn key_grants(db: &Database, key_id: &str) -> Result<Vec<Value>> {
    let rows = sqlx::query(&db.sql(
        "SELECT g.library_id,g.role,l.name AS library_name
         FROM api_key_grants g LEFT JOIN libraries l ON l.id=g.library_id
         WHERE g.key_id=? ORDER BY g.library_id",
    ))
    .bind(key_id)
    .fetch_all(&db.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            json!({
                "library_id": row.try_get::<String,_>("library_id").unwrap_or_default(),
                "library_name": row.try_get::<Option<String>,_>("library_name").ok().flatten(),
                "role": row.try_get::<String,_>("role").unwrap_or_default(),
            })
        })
        .collect())
}

pub async fn list_api_keys(
    db: &Database,
    config: &Config,
    principal_id: &str,
) -> Result<Vec<Value>> {
    let rows = sqlx::query(&db.sql(
        "SELECT key_id FROM api_keys WHERE principal_id=? AND revoked_at IS NULL ORDER BY created_at DESC",
    ))
    .bind(principal_id)
    .fetch_all(&db.pool)
    .await?;
    let mut keys = Vec::new();
    for row in rows {
        if let Some(key) = public_key(db, config, &row.try_get::<String, _>("key_id")?).await? {
            keys.push(key);
        }
    }
    Ok(keys)
}

pub async fn update_key(
    db: &Database,
    config: &Config,
    principal_id: &str,
    key_id: &str,
    label: Option<&str>,
    grants: Option<Vec<(String, String)>>,
) -> Result<Option<Value>> {
    let owned: Option<String> = sqlx::query_scalar(&db.sql(
        "SELECT key_id FROM api_keys WHERE key_id=? AND principal_id=? AND revoked_at IS NULL",
    ))
    .bind(key_id)
    .bind(principal_id)
    .fetch_optional(&db.pool)
    .await?;
    if owned.is_none() {
        return Ok(None);
    }
    let resolved = match grants {
        Some(grants) => {
            let personal: Option<String> = sqlx::query_scalar(&db.sql(
                "SELECT id FROM libraries WHERE kind='personal' AND owner_principal_id=? LIMIT 1",
            ))
            .bind(principal_id)
            .fetch_optional(&db.pool)
            .await?;
            let personal_library = personal.unwrap_or_else(|| personal_library_id(principal_id));
            Some(
                resolve_key_grants_for_principal(
                    db,
                    config,
                    principal_id,
                    &personal_library,
                    grants,
                )
                .await?,
            )
        }
        None => None,
    };
    let mut tx = db.pool.begin().await?;
    if let Some(label) = label {
        sqlx::query(&db.sql("UPDATE api_keys SET label=? WHERE key_id=?"))
            .bind(normalize_key_label(label))
            .bind(key_id)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(grants) = resolved {
        sqlx::query(&db.sql("DELETE FROM api_key_grants WHERE key_id=?"))
            .bind(key_id)
            .execute(&mut *tx)
            .await?;
        for (library_id, role) in grants {
            sqlx::query(&db.sql(
                "INSERT INTO api_key_grants(key_id,library_id,role) VALUES (?,?,?)",
            ))
            .bind(key_id)
            .bind(library_id)
            .bind(role)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    public_key(db, config, key_id).await
}

pub async fn delete_api_key(db: &Database, principal_id: &str, key_id: &str) -> Result<bool> {
    let mut tx = db.pool.begin().await?;
    let owned: Option<String> = sqlx::query_scalar(&db.sql(
        "SELECT key_id FROM api_keys WHERE key_id=? AND principal_id=? AND revoked_at IS NULL",
    ))
    .bind(key_id)
    .bind(principal_id)
    .fetch_optional(&mut *tx)
    .await?;
    if owned.is_none() {
        tx.rollback().await.ok();
        return Ok(false);
    }
    sqlx::query(&db.sql("DELETE FROM api_key_grants WHERE key_id=?"))
        .bind(key_id)
        .execute(&mut *tx)
        .await?;
    let result = sqlx::query(&db.sql(
        "DELETE FROM api_keys WHERE key_id=? AND principal_id=?",
    ))
    .bind(key_id)
    .bind(principal_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(result.rows_affected() == 1)
}

// ---------------------------------------------------------------- libraries

pub async fn library(db: &Database, library_id: &str) -> Result<Option<Value>> {
    let row = sqlx::query(&db.sql(
        "SELECT id,org_id,name,visibility,kind,owner_principal_id,write_buffer_hours,
                deletion_protection,retention_days
         FROM libraries WHERE id=?",
    ))
    .bind(library_id)
    .fetch_optional(&db.pool)
    .await?;
    Ok(row.map(|row| {
        json!({
            "library_id": row.try_get::<String,_>("id").unwrap_or_default(),
            "org_id": row.try_get::<String,_>("org_id").unwrap_or_default(),
            "name": row.try_get::<String,_>("name").unwrap_or_default(),
            "visibility": row.try_get::<String,_>("visibility").unwrap_or_default(),
            "kind": row.try_get::<String,_>("kind").unwrap_or_default(),
            "owner_principal_id": row.try_get::<Option<String>,_>("owner_principal_id").ok().flatten(),
            "write_buffer_hours": row.try_get::<i64,_>("write_buffer_hours").unwrap_or(24),
            "deletion_protection": row.try_get::<i64,_>("deletion_protection").unwrap_or(0) != 0,
            "retention_days": row.try_get::<i64,_>("retention_days").unwrap_or(30),
        })
    }))
}

pub async fn list_libraries(db: &Database, principal_id: &str) -> Result<Vec<Value>> {
    let ids = auth::entitled_libraries(db, principal_id).await?;
    let mut out = Vec::new();
    for id in ids {
        if let Some(value) = library(db, &id).await? {
            out.push(value);
        }
    }
    out.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or_default()
            .cmp(b["name"].as_str().unwrap_or_default())
    });
    Ok(out)
}

pub async fn library_stats(db: &Database, library_id: &str) -> Result<Option<Value>> {
    if library(db, library_id).await?.is_none() {
        return Ok(None);
    }
    let cases: i64 =
        sqlx::query_scalar(&db.sql("SELECT COUNT(*) FROM cases WHERE library_id=?"))
            .bind(library_id)
            .fetch_one(&db.pool)
            .await?;
    let rows = sqlx::query(&db.sql(
        "SELECT status, COUNT(*) AS c FROM records WHERE library_id=? GROUP BY status",
    ))
    .bind(library_id)
    .fetch_all(&db.pool)
    .await?;
    let mut by_status = BTreeMap::new();
    for row in rows {
        by_status.insert(
            row.try_get::<String, _>("status")?,
            row.try_get::<i64, _>("c")?,
        );
    }
    let outcomes = sqlx::query(&db.sql(
        "SELECT outcome, COUNT(*) AS c FROM records
         WHERE library_id=? AND status='active' GROUP BY outcome ORDER BY c DESC, outcome",
    ))
    .bind(library_id)
    .fetch_all(&db.pool)
    .await?;
    let outcomes: Vec<Value> = outcomes
        .into_iter()
        .map(|row| {
            json!({
                "outcome": row.try_get::<String,_>("outcome").unwrap_or_default(),
                "count": row.try_get::<i64,_>("c").unwrap_or(0),
            })
        })
        .collect();
    Ok(Some(json!({
        "cases": cases,
        "records": {"by_status": by_status, "total": by_status.values().sum::<i64>()},
        "outcomes": outcomes,
    })))
}

pub async fn list_library_records(
    db: &Database,
    library_id: &str,
    status: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<(Vec<Value>, i64)> {
    let (total, rows) = match status {
        Some(status) => {
            let total: i64 = sqlx::query_scalar(&db.sql(
                "SELECT COUNT(*) FROM records WHERE library_id=? AND status=?",
            ))
            .bind(library_id)
            .bind(status)
            .fetch_one(&db.pool)
            .await?;
            let rows = sqlx::query(&db.sql(
                "SELECT id,status,problem,outcome,result_summary,created_at,created_by,case_id
                 FROM records WHERE library_id=? AND status=? ORDER BY created_at DESC LIMIT ? OFFSET ?",
            ))
            .bind(library_id)
            .bind(status)
            .bind(limit)
            .bind(offset)
            .fetch_all(&db.pool)
            .await?;
            (total, rows)
        }
        None => {
            let total: i64 =
                sqlx::query_scalar(&db.sql("SELECT COUNT(*) FROM records WHERE library_id=?"))
                    .bind(library_id)
                    .fetch_one(&db.pool)
                    .await?;
            let rows = sqlx::query(&db.sql(
                "SELECT id,status,problem,outcome,result_summary,created_at,created_by,case_id
                 FROM records WHERE library_id=? ORDER BY created_at DESC LIMIT ? OFFSET ?",
            ))
            .bind(library_id)
            .bind(limit)
            .bind(offset)
            .fetch_all(&db.pool)
            .await?;
            (total, rows)
        }
    };
    let records = rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.try_get::<String,_>("id").unwrap_or_default(),
                "status": row.try_get::<String,_>("status").unwrap_or_default(),
                "problem": row.try_get::<String,_>("problem").unwrap_or_default(),
                "outcome": row.try_get::<String,_>("outcome").unwrap_or_default(),
                "result_summary": row.try_get::<String,_>("result_summary").unwrap_or_default(),
                "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
                "created_by": row.try_get::<Option<String>,_>("created_by").ok().flatten(),
                "case_id": row.try_get::<Option<String>,_>("case_id").ok().flatten(),
            })
        })
        .collect();
    Ok((records, total))
}

pub async fn list_library_grants(db: &Database, library_id: &str) -> Result<Vec<Value>> {
    let rows = sqlx::query(&db.sql(
        "SELECT g.library_id,g.principal_id,g.role,g.created_at,g.created_by,g.created_by,
                p.display_name
         FROM library_grants g LEFT JOIN principals p ON p.id=g.principal_id
         WHERE g.library_id=? ORDER BY g.created_at",
    ))
    .bind(library_id)
    .fetch_all(&db.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            json!({
                "library_id": row.try_get::<String,_>("library_id").unwrap_or_default(),
                "principal_id": row.try_get::<String,_>("principal_id").unwrap_or_default(),
                "display_name": row.try_get::<Option<String>,_>("display_name").ok().flatten(),
                "role": row.try_get::<String,_>("role").unwrap_or_default(),
                "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
                "created_by": row.try_get::<Option<String>,_>("created_by").ok().flatten(),
            })
        })
        .collect())
}

pub async fn add_library_grant(
    db: &Database,
    library_id: &str,
    principal_id: &str,
    role: &str,
    created_by: &str,
) -> Result<()> {
    anyhow::ensure!(
        matches!(role, "reader" | "writer" | "maintainer"),
        "invalid grant role"
    );
    sqlx::query(&db.sql(
        "INSERT INTO library_grants(library_id,principal_id,role,created_at,created_by)
         VALUES (?,?,?,?,?) ON CONFLICT(library_id,principal_id) DO UPDATE SET role=excluded.role",
    ))
    .bind(library_id)
    .bind(principal_id)
    .bind(role)
    .bind(Utc::now().to_rfc3339())
    .bind(created_by)
    .execute(&db.pool)
    .await?;
    Ok(())
}

pub async fn remove_library_grant(
    db: &Database,
    library_id: &str,
    principal_id: &str,
) -> Result<bool> {
    let result = sqlx::query(&db.sql(
        "DELETE FROM library_grants WHERE library_id=? AND principal_id=?",
    ))
    .bind(library_id)
    .bind(principal_id)
    .execute(&db.pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn set_write_buffer_hours(db: &Database, library_id: &str, hours: i64) -> Result<()> {
    sqlx::query(&db.sql("UPDATE libraries SET write_buffer_hours=? WHERE id=?"))
        .bind(hours)
        .bind(library_id)
        .execute(&db.pool)
        .await?;
    Ok(())
}

pub async fn library_storage(db: &Database, library_id: &str) -> Result<Value> {
    let used: i64 = if db.backend == crate::database::Backend::Postgres {
        sqlx::query_scalar(&db.sql(
            "SELECT COALESCE(SUM(octet_length(problem)+octet_length(outcome)
               +octet_length(result_summary)+octet_length(payload_json::text)),0)::BIGINT
             FROM records WHERE library_id=? AND status IN ('active','buffered','draft')",
        ))
        .bind(library_id)
        .fetch_one(&db.pool)
        .await?
    } else {
        sqlx::query_scalar(&db.sql(
            "SELECT CAST(COALESCE(SUM(
               LENGTH(CAST(problem AS BLOB))+LENGTH(CAST(outcome AS BLOB))
               +LENGTH(CAST(result_summary AS BLOB))
               +LENGTH(CAST(COALESCE(payload_json,'') AS BLOB))),0) AS BIGINT)
             FROM records WHERE library_id=? AND status IN ('active','buffered','draft')",
        ))
        .bind(library_id)
        .fetch_one(&db.pool)
        .await?
    };
    let count: i64 =
        sqlx::query_scalar(&db.sql("SELECT COUNT(*) FROM records WHERE library_id=?"))
            .bind(library_id)
            .fetch_one(&db.pool)
            .await?;
    Ok(json!({
        "library_id": library_id,
        "used_bytes": used,
        "record_count": count,
    }))
}

// -------------------------------------------------------------------- search

pub struct SearchOptions<'a> {
    pub query: &'a str,
    pub limit: usize,
    pub explain: bool,
    pub vector_threshold: f64,
}

/// Backwards-compatible direct-search entry point (tests and non-MCP callers).
/// MCP passes the runtime `Config.ranking` through `search_records_with_config`.
pub async fn search_records(
    db: &Database,
    embedder: Option<&EmbeddingClient>,
    actor: &Actor,
    options: SearchOptions<'_>,
) -> Result<(Vec<Value>, Value, Vec<String>)> {
    search_records_with_config(
        db,
        embedder,
        actor,
        options,
        &crate::ranking::RankingConfig::default(),
    )
    .await
}

pub async fn search_records_with_config(
    db: &Database,
    embedder: Option<&EmbeddingClient>,
    actor: &Actor,
    options: SearchOptions<'_>,
    ranking: &crate::ranking::RankingConfig,
) -> Result<(Vec<Value>, Value, Vec<String>)> {
    let query = options.query.trim();
    if query.is_empty() {
        return Ok((Vec::new(), json!({}), Vec::new()));
    }
    let libraries = accessible_libraries(db, actor).await?;
    if libraries.is_empty() {
        return Ok((Vec::new(), json!({}), Vec::new()));
    }
    let pool_limit = (options.limit * 4).max(40);
    let mut warnings = Vec::new();
    let tokens: Vec<String> = query
        .split_whitespace()
        .filter(|token| token.len() >= 2)
        .take(10)
        .map(|token| token.to_lowercase())
        .collect();

    // Relevance is computed over the full matching corpus and only then
    // truncated. Recency is never used as a pre-ranking proxy: an older record
    // matching several query tokens must outrank many recent weak one-token
    // matches (design/12 §3.3 / §7.2 pool stability).
    let lexical_rows = lexical_candidate_rows(db, actor, &libraries, &tokens, pool_limit).await?;
    let mut lexical: HashMap<String, f64> = HashMap::new();
    for record in &lexical_rows {
        let problem = record["problem"]
            .as_str()
            .unwrap_or_default()
            .to_lowercase();
        let summary = record["result_summary"]
            .as_str()
            .unwrap_or_default()
            .to_lowercase();
        if tokens.is_empty() {
            continue;
        }
        let mut raw = 0.0;
        for token in &tokens {
            if problem.contains(token) {
                raw += 2.0;
            }
            if summary.contains(token) {
                raw += 1.0;
            }
        }
        let score = raw / (tokens.len() as f64 * 3.0);
        if score > 0.0 {
            lexical.insert(record["id"].as_str().unwrap_or_default().to_owned(), score);
        }
    }
    let lexical_max = lexical.values().copied().fold(0.0f64, f64::max);
    let lexical_normalized: HashMap<String, f64> = lexical
        .iter()
        .map(|(id, score)| {
            (
                id.clone(),
                if lexical_max > 0.0 {
                    score / lexical_max
                } else {
                    0.0
                },
            )
        })
        .collect();

    let mut vector_scores: HashMap<String, f64> = HashMap::new();
    if let Some(embedder) = embedder {
        if embedder.enabled() {
            match embedder.embed_query(query).await {
                Ok(query_vector) => {
                    let vectors = load_versioned_vectors(db, &libraries).await?;
                    for (record_id, vector) in vectors {
                        if let Ok(score) = cosine_similarity(&query_vector, &vector) {
                            if score > 0.0 {
                                vector_scores.insert(record_id, score as f64);
                            }
                        }
                    }
                }
                Err(error) => warnings.push(format!(
                    "embedding unavailable; using lexical fallback: {error}"
                )),
            }
        } else {
            warnings.push(
                "embedding credential not configured; using lexical fallback".to_owned(),
            );
        }
    } else {
        warnings.push("embeddings disabled; using lexical fallback".to_owned());
    }

    let candidate_ids: BTreeSet<String> = lexical_normalized
        .keys()
        .chain(vector_scores.keys())
        .cloned()
        .collect();
    let mut relevance: HashMap<String, f64> = HashMap::new();
    let use_normalized_lexical = !vector_scores.is_empty();
    for id in candidate_ids {
        let vector = vector_scores.get(&id).copied().unwrap_or(0.0);
        let fts = if use_normalized_lexical {
            lexical_normalized.get(&id).copied().unwrap_or(0.0)
        } else {
            lexical.get(&id).copied().unwrap_or(0.0)
        };
        let score = if vector > 0.0 && fts > 0.0 {
            vector.max(0.4 * fts + 0.6 * vector)
        } else if vector > 0.0 {
            vector
        } else if use_normalized_lexical {
            fts * 0.5
        } else {
            fts
        };
        relevance.insert(id, score.clamp(0.0, 1.0));
    }
    relevance.retain(|_, score| *score >= options.vector_threshold);
    if relevance.is_empty() {
        return Ok((Vec::new(), json!({}), warnings));
    }

    let record_ids: Vec<String> = relevance.keys().cloned().collect();
    let candidates = fetch_records_by_ids(db, actor, &libraries, &record_ids).await?;
    let feedback = feedback_summaries(db, &record_ids).await?;
    let superseded = superseded_ids(db, &record_ids, &libraries).await?;
    let mut inputs = Vec::new();
    for (record_id, score) in &relevance {
        let Some(record) = candidates.iter().find(|record| record["id"] == *record_id) else {
            continue;
        };
        let (up, down) = feedback.get(record_id).copied().unwrap_or((0, 0));
        inputs.push(RankInput {
            record_id: record_id.clone(),
            relevance: *score,
            up,
            down,
            superseded: superseded.contains(record_id),
            refuted: false,
            verified_override: false,
            created_at: record["created_at"].as_str().map(str::to_owned),
        });
    }
    let ranked = rank(&inputs, ranking, Utc::now());
    let mut explain_map = serde_json::Map::new();
    let mut hits = Vec::new();
    for result in ranked {
        if result.is_wrong() && ranking.hide_clearly_wrong {
            continue;
        }
        let Some(record) = candidates
            .iter()
            .find(|record| record["id"] == Value::String(result.record_id.clone()))
        else {
            continue;
        };
        if options.explain {
            let input = inputs.iter().find(|i| i.record_id == result.record_id);
            explain_map.insert(
                result.record_id.clone(),
                json!({
                    "rank": result.explain(),
                    "feedback": {
                        "up": input.map(|i| i.up).unwrap_or(0),
                        "down": input.map(|i| i.down).unwrap_or(0)
                    },
                }),
            );
        }
        hits.push(record.clone());
        if hits.len() >= options.limit {
            break;
        }
    }
    Ok((hits, Value::Object(explain_map), warnings))
}

async fn accessible_libraries(db: &Database, actor: &Actor) -> Result<BTreeSet<String>> {
    if actor.is_admin {
        let rows = sqlx::query("SELECT id FROM libraries")
            .fetch_all(&db.pool)
            .await?;
        return Ok(rows
            .into_iter()
            .filter_map(|row| row.try_get::<String, _>("id").ok())
            .collect());
    }
    if !actor.is_authenticated() {
        let rows = sqlx::query(
            "SELECT id FROM libraries WHERE visibility='public' OR kind='community'",
        )
        .fetch_all(&db.pool)
        .await?;
        return Ok(rows
            .into_iter()
            .filter_map(|row| row.try_get::<String, _>("id").ok())
            .collect());
    }
    if actor.via == "db_api_key" {
        // Explicit API-key grants are a capability ceiling: never inherit the
        // owner's unrelated entitlements.
        return Ok(actor.readable.clone());
    }
    let mut libraries = actor.readable.clone();
    libraries.extend(auth::entitled_libraries(db, &actor.principal_id).await?);
    Ok(libraries)
}

async fn lexical_candidate_rows(
    db: &Database,
    actor: &Actor,
    libraries: &BTreeSet<String>,
    tokens: &[String],
    limit: usize,
) -> Result<Vec<Value>> {
    if tokens.is_empty() || libraries.is_empty() {
        return Ok(Vec::new());
    }
    let lib_placeholders = std::iter::repeat("?")
        .take(libraries.len())
        .collect::<Vec<_>>()
        .join(",");
    let mut visibility = "status='active'".to_owned();
    if actor.is_authenticated() {
        visibility = "(status='active' OR (status='buffered' AND created_by=?))".to_owned();
    }
    // Candidate filter mirrors the legacy record_search_index scan: any token
    // may match problem/outcome/summary. The ORDER BY relevance expression is
    // the legacy weighted-token score (problem=2, summary=1), so truncation
    // happens after full-corpus relevance rather than by recency.
    let token_clauses = tokens
        .iter()
        .map(|_| "(LOWER(problem) LIKE ? OR LOWER(outcome) LIKE ? OR LOWER(result_summary) LIKE ?)")
        .collect::<Vec<_>>()
        .join(" OR ");
    let score_expr = tokens
        .iter()
        .map(|_| {
            "(CASE WHEN LOWER(problem) LIKE ? THEN 2 ELSE 0 END \
             + CASE WHEN LOWER(result_summary) LIKE ? THEN 1 ELSE 0 END)"
        })
        .collect::<Vec<_>>()
        .join(" + ");
    let sql = format!(
        "SELECT id,library_id,status,created_at,created_by,case_id,problem,outcome,result_summary
         FROM records
         WHERE library_id IN ({lib_placeholders}) AND {visibility}
           AND ({token_clauses})
         ORDER BY ({score_expr}) DESC, created_at DESC, id DESC LIMIT ?"
    );
    let adapted = db.sql(&sql);
    let mut query = sqlx::query(&adapted);
    for library_id in libraries {
        query = query.bind(library_id);
    }
    if actor.is_authenticated() {
        query = query.bind(&actor.principal_id);
    }
    for token in tokens {
        let pattern = format!("%{}%", token.chars().take(200).collect::<String>());
        query = query.bind(pattern.clone()).bind(pattern.clone()).bind(pattern);
    }
    for token in tokens {
        let pattern = format!("%{}%", token.chars().take(200).collect::<String>());
        query = query.bind(pattern.clone()).bind(pattern);
    }
    query = query.bind(limit as i64);
    let rows = query.fetch_all(&db.pool).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.try_get::<String,_>("id").unwrap_or_default(),
                "library_id": row.try_get::<String,_>("library_id").unwrap_or_default(),
                "status": row.try_get::<String,_>("status").unwrap_or_default(),
                "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
                "created_by": row.try_get::<Option<String>,_>("created_by").ok().flatten(),
                "case_id": row.try_get::<Option<String>,_>("case_id").ok().flatten(),
                "problem": row.try_get::<String,_>("problem").unwrap_or_default(),
                "outcome": row.try_get::<String,_>("outcome").unwrap_or_default(),
                "result_summary": row.try_get::<String,_>("result_summary").unwrap_or_default(),
            })
        })
        .collect())
}

async fn fetch_records_by_ids(
    db: &Database,
    actor: &Actor,
    libraries: &BTreeSet<String>,
    record_ids: &[String],
) -> Result<Vec<Value>> {
    if record_ids.is_empty() || libraries.is_empty() {
        return Ok(Vec::new());
    }
    let id_placeholders = std::iter::repeat("?")
        .take(record_ids.len())
        .collect::<Vec<_>>()
        .join(",");
    let lib_placeholders = std::iter::repeat("?")
        .take(libraries.len())
        .collect::<Vec<_>>()
        .join(",");
    let mut visibility = "status='active'".to_owned();
    if actor.is_authenticated() {
        visibility = "(status='active' OR (status='buffered' AND created_by=?))".to_owned();
    }
    let sql = format!(
        "SELECT id,library_id,status,created_at,created_by,case_id,problem,outcome,result_summary
         FROM records
         WHERE id IN ({id_placeholders}) AND library_id IN ({lib_placeholders}) AND {visibility}"
    );
    let adapted = db.sql(&sql);
    let mut query = sqlx::query(&adapted);
    for record_id in record_ids {
        query = query.bind(record_id);
    }
    for library_id in libraries {
        query = query.bind(library_id);
    }
    if actor.is_authenticated() {
        query = query.bind(&actor.principal_id);
    }
    let rows = query.fetch_all(&db.pool).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.try_get::<String,_>("id").unwrap_or_default(),
                "library_id": row.try_get::<String,_>("library_id").unwrap_or_default(),
                "status": row.try_get::<String,_>("status").unwrap_or_default(),
                "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
                "created_by": row.try_get::<Option<String>,_>("created_by").ok().flatten(),
                "case_id": row.try_get::<Option<String>,_>("case_id").ok().flatten(),
                "problem": row.try_get::<String,_>("problem").unwrap_or_default(),
                "outcome": row.try_get::<String,_>("outcome").unwrap_or_default(),
                "result_summary": row.try_get::<String,_>("result_summary").unwrap_or_default(),
            })
        })
        .collect())
}

async fn load_versioned_vectors(
    db: &Database,
    libraries: &BTreeSet<String>,
) -> Result<Vec<(String, Vec<f32>)>> {
    let placeholders = std::iter::repeat("?")
        .take(libraries.len())
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT record_id,embedding FROM record_embeddings_versioned
         WHERE model=? AND dimensions=? AND input_format=?
           AND status='active' AND library_id IN ({placeholders})"
    );
    let adapted = db.sql(&sql);
    let mut query = sqlx::query(&adapted)
        .bind(crate::config::FLASH_MODEL)
        .bind(crate::config::FLASH_DIMENSIONS as i64)
        .bind(crate::config::EMBEDDING_FORMAT);
    for library_id in libraries {
        query = query.bind(library_id);
    }
    let rows = query.fetch_all(&db.pool).await?;
    let mut out = Vec::new();
    for row in rows {
        let id: String = row.try_get("record_id")?;
        let blob: Vec<u8> = row.try_get("embedding")?;
        if let Ok(vector) = deserialize_f32_le(&blob) {
            if vector.len() == crate::config::FLASH_DIMENSIONS {
                out.push((id, vector));
            }
        }
    }
    Ok(out)
}

async fn feedback_summaries(
    db: &Database,
    record_ids: &[String],
) -> Result<HashMap<String, (i64, i64)>> {
    let mut out = HashMap::new();
    for record_id in record_ids {
        let row = sqlx::query(&db.sql(
            "SELECT
               CAST(SUM(CASE WHEN vote=1 THEN 1 ELSE 0 END) AS BIGINT) AS up,
               CAST(SUM(CASE WHEN vote=-1 THEN 1 ELSE 0 END) AS BIGINT) AS down
             FROM record_feedback WHERE record_id=?",
        ))
        .bind(record_id)
        .fetch_one(&db.pool)
        .await?;
        let up = row.try_get::<Option<i64>, _>("up").ok().flatten().unwrap_or(0);
        let down = row
            .try_get::<Option<i64>, _>("down")
            .ok()
            .flatten()
            .unwrap_or(0);
        out.insert(record_id.clone(), (up, down));
    }
    Ok(out)
}

async fn superseded_ids(
    db: &Database,
    record_ids: &[String],
    libraries: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for record_id in record_ids {
        for library_id in libraries {
            let count: i64 = sqlx::query_scalar(&db.sql(
                "SELECT COUNT(*) FROM record_relations r
                 JOIN records src ON src.id=r.source_id
                 WHERE r.relation_type='supersedes' AND r.target_id=?
                   AND src.status='active' AND src.library_id=?",
            ))
            .bind(record_id)
            .bind(library_id)
            .fetch_one(&db.pool)
            .await?;
            if count > 0 {
                out.insert(record_id.clone());
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Actor;
    use crate::schema;
    use secrecy::SecretString;

    async fn db() -> Database {
        let db = Database::connect(&SecretString::from("sqlite::memory:".to_owned()))
            .await
            .unwrap();
        schema::initialize(&db).await.unwrap();
        db
    }

    #[tokio::test]
    async fn personal_org_and_library_are_deterministic_and_idempotent() {
        let db = db().await;
        let org = ensure_personal_org(&db, "user:local:test", "Test").await.unwrap();
        let again = ensure_personal_org(&db, "user:local:test", "Test").await.unwrap();
        assert_eq!(org, again);
        assert_eq!(org, personal_org_id("user:local:test"));
        let lib = ensure_personal_library(&db, "user:local:test", "Test", Some(&org))
            .await
            .unwrap();
        assert_eq!(lib["library_id"], personal_library_id("user:local:test"));
        let accounts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM billing_accounts")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(accounts, 1);
    }

    #[tokio::test]
    async fn effective_rpm_uses_plan_and_override() {
        let db = db().await;
        sqlx::query("INSERT INTO principals(id,kind,display_name,created_at,plan_code) VALUES ('user:local:test','user','Test','2025-01-01T00:00:00Z','pro')")
            .execute(&db.pool).await.unwrap();
        let config = Config::from_env().unwrap();
        let rpm = effective_rpm(&db, &config, "user:local:test", None).await.unwrap();
        assert_eq!(rpm, 120);
        let org = ensure_personal_org(&db, "user:local:test", "Test").await.unwrap();
        let ba = ensure_org_billing_account(&db, &org, "free").await.unwrap();
        sqlx::query("INSERT INTO quota_overrides(billing_account_id,quota_key,value) VALUES (?,'rpm',999)")
            .bind(&ba).execute(&db.pool).await.unwrap();
        let rpm = effective_rpm(&db, &config, "user:local:test", Some(&ba)).await.unwrap();
        assert_eq!(rpm, 999);
    }

    #[tokio::test]
    async fn search_uses_lexical_fallback_without_embeddings() {
        let db = db().await;
        sqlx::query("INSERT INTO records(id,library_id,status,problem,outcome,result_summary,payload_json,created_at) VALUES ('r1','lib_default','active','disk full error','fixed','clean logs','{}','2025-01-01T00:00:00Z')")
            .execute(&db.pool).await.unwrap();
        sqlx::query("INSERT INTO records(id,library_id,status,problem,outcome,result_summary,payload_json,created_at) VALUES ('r2','lib_default','active','network timeout','fixed','retry','{}','2025-01-02T00:00:00Z')")
            .execute(&db.pool).await.unwrap();
        let actor = Actor::anonymous();
        let (hits, _, warnings) = search_records(
            &db,
            None,
            &actor,
            SearchOptions { query: "disk full", limit: 10, explain: true, vector_threshold: 0.35 },
        )
        .await
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["id"], "r1");
        assert!(!warnings.is_empty());
    }

    #[tokio::test]
    async fn configured_hide_clearly_wrong_controls_superseded_records() {
        let db = db().await;
        for (id, problem) in [
            ("good", "mihomo proxy docker good"),
            ("stale", "mihomo proxy docker stale"),
            ("replacement", "mihomo proxy docker replacement"),
        ] {
            sqlx::query("INSERT INTO records(id,library_id,status,problem,outcome,result_summary,payload_json,created_at) VALUES (?,'lib_default','active',?,'resolved','ok','{}','2026-01-01T00:00:00Z')")
                .bind(id).bind(problem).execute(&db.pool).await.unwrap();
        }
        sqlx::query("INSERT INTO record_relations(source_id,target_id,relation_type,created_at) VALUES ('replacement','stale','supersedes','2026-01-01T00:00:00Z')")
            .execute(&db.pool).await.unwrap();
        let actor = Actor::anonymous();
        let mut hidden = crate::ranking::RankingConfig::default();
        hidden.hide_clearly_wrong = true;
        let (hits, _, _) = search_records_with_config(
            &db,
            None,
            &actor,
            SearchOptions { query: "mihomo proxy docker", limit: 10, explain: false, vector_threshold: 0.1 },
            &hidden,
        ).await.unwrap();
        assert!(hits.iter().all(|hit| hit["id"] != "stale"));
        let mut visible = hidden.clone();
        visible.hide_clearly_wrong = false;
        let (hits, _, _) = search_records_with_config(
            &db,
            None,
            &actor,
            SearchOptions { query: "mihomo proxy docker", limit: 10, explain: false, vector_threshold: 0.1 },
            &visible,
        ).await.unwrap();
        assert_eq!(hits.last().map(|hit| hit["id"].clone()), Some(json!("stale")));
    }

    #[tokio::test]
    async fn configured_ranking_thresholds_are_applied() {
        let db = db().await;
        sqlx::query("INSERT INTO records(id,library_id,status,problem,outcome,result_summary,payload_json,created_at) VALUES ('r1','lib_default','active','mihomo proxy docker','resolved','ok','{}','2026-01-01T00:00:00Z')")
            .execute(&db.pool).await.unwrap();
        let actor = Actor::anonymous();
        let (default_hits, _, _) = search_records_with_config(
            &db,
            None,
            &actor,
            SearchOptions { query: "mihomo proxy docker", limit: 5, explain: false, vector_threshold: 0.1 },
            &crate::ranking::RankingConfig::default(),
        ).await.unwrap();
        assert_eq!(default_hits.len(), 1);
        let mut strict = crate::ranking::RankingConfig::default();
        strict.t_floor = 1.0;
        strict.hide_clearly_wrong = true;
        let (strict_hits, _, _) = search_records_with_config(
            &db,
            None,
            &actor,
            SearchOptions { query: "mihomo proxy docker", limit: 5, explain: false, vector_threshold: 0.1 },
            &strict,
        ).await.unwrap();
        assert!(strict_hits.is_empty(), "configured t_floor must be honored");
    }

    #[tokio::test]
    async fn older_exact_match_beats_recent_weak_matches() {
        let db = db().await;
        sqlx::query("INSERT INTO records(id,library_id,status,problem,outcome,result_summary,payload_json,created_at) VALUES ('old','lib_default','active','alpha beta gamma','fixed','exact three token answer','{}','2020-01-01T00:00:00Z')")
            .execute(&db.pool).await.unwrap();
        for index in 0..80 {
            sqlx::query("INSERT INTO records(id,library_id,status,problem,outcome,result_summary,payload_json,created_at) VALUES (?, 'lib_default','active','alpha only','fixed','weak common token','{}',?)")
                .bind(format!("recent-{index}"))
                .bind(format!("2026-01-{:02}T00:00:00Z", (index % 28) + 1))
                .execute(&db.pool).await.unwrap();
        }
        let actor = Actor::anonymous();
        let (hits, _, _) = search_records(
            &db,
            None,
            &actor,
            SearchOptions { query: "alpha beta gamma", limit: 10, explain: false, vector_threshold: 0.35 },
        )
        .await
        .unwrap();
        assert!(
            hits.iter().any(|hit| hit["id"] == "old"),
            "full-corpus relevance must retain the older three-token match"
        );
    }

    #[tokio::test]
    async fn keys_are_encrypted_and_resolvable() {
        let db = db().await;
        sqlx::query("INSERT INTO principals(id,kind,display_name,created_at) VALUES ('user:local:test','user','Test','2025-01-01T00:00:00Z')")
            .execute(&db.pool).await.unwrap();
        let config = Config::from_env().unwrap();
        ensure_personal_org(&db, "user:local:test", "Test").await.unwrap();
        let created = create_api_key(&db, &config, "user:local:test", "Test", "laptop", None)
            .await
            .unwrap();
        let plaintext = created["plaintext_key"].as_str().unwrap();
        let resolved = auth::resolve_api_key(&db, plaintext).await.unwrap().unwrap();
        assert_eq!(resolved.principal_id, "user:local:test");
        assert!(resolved.writable.contains("lib_default"));
        let stored: String = sqlx::query_scalar("SELECT key_ciphertext FROM api_keys LIMIT 1")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_ne!(stored, plaintext);
    }
}
