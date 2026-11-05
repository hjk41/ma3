//! Writer for the planned v2 rows (steps 1–8, one transaction).

use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE;
use fernet::Fernet;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;

use crate::crypto::{encrypt_secret, sha256_hex};

use super::plan::{Plan, PlannedRecord};

const BUSINESS_TABLES: &[&str] = &[
    "attestation_events",
    "attestations",
    "record_links",
    "flags",
    "records",
    "api_keys",
    "oauth_codes",
    "oauth_tokens",
    "oauth_grants",
    "sessions",
    "jobs",
    "rate_counters",
    "search_logs",
    "org_usage_daily",
    "org_members",
    "org_invites",
    "subscriptions",
    "payment_orders",
    "payment_events",
    "spaces",
    "orgs",
    "local_passwords",
    "identities",
    "users",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedApiKey {
    pub key_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ApiKeyResult {
    pub migrated: usize,
    pub skipped: Vec<SkippedApiKey>,
}

/// Delete every v2 business row in FK-safe order, leaving migrations and the
/// v1 `public` schema untouched.
pub async fn clear(conn: &mut PgConnection) -> Result<()> {
    for table in BUSINESS_TABLES {
        let sql = format!("DELETE FROM {table}");
        sqlx::query(&sql).execute(&mut *conn).await?;
    }
    Ok(())
}

pub async fn import(
    conn: &mut PgConnection,
    plan: &Plan,
    v1_key_secret: Option<&str>,
    v2_secret_key: Option<&[u8; 32]>,
) -> Result<ApiKeyResult> {
    for user in &plan.users {
        sqlx::query(
            "INSERT INTO users (id, public_id, display_name, created_at) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(&user.id)
        .bind(&user.public_id)
        .bind(&user.display_name)
        .bind(user.created_at)
        .execute(&mut *conn)
        .await?;
    }
    for identity in &plan.identities {
        sqlx::query(
            "INSERT INTO identities (provider, subject, user_id, created_at) \
             VALUES ($1, $2, $3, $4) ON CONFLICT (provider, subject) DO NOTHING",
        )
        .bind(identity.provider)
        .bind(&identity.subject)
        .bind(&identity.user_id)
        .bind(identity.created_at)
        .execute(&mut *conn)
        .await?;
    }
    for password in &plan.passwords {
        sqlx::query(
            "INSERT INTO local_passwords (user_id, password_hash, updated_at) \
             VALUES ($1, $2, $3)",
        )
        .bind(&password.user_id)
        .bind(&password.password_hash)
        .bind(password.updated_at)
        .execute(&mut *conn)
        .await?;
    }
    for org in &plan.orgs {
        sqlx::query(
            "INSERT INTO orgs (id, slug, name, created_by, trial_ends_at, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(&org.id)
        .bind(&org.slug)
        .bind(&org.name)
        .bind(&org.created_by)
        .bind(org.trial_ends_at)
        .bind(org.created_at)
        .execute(&mut *conn)
        .await?;
    }
    for member in &plan.members {
        sqlx::query(
            "INSERT INTO org_members (org_id, user_id, role, joined_at) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(&member.org_id)
        .bind(&member.user_id)
        .bind(member.role)
        .bind(member.joined_at)
        .execute(&mut *conn)
        .await?;
    }
    for space in &plan.spaces {
        sqlx::query(
            "INSERT INTO spaces (id, kind, owner_user_id, owner_org_id, created_at) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&space.id)
        .bind(space.kind)
        .bind(&space.owner_user_id)
        .bind(&space.owner_org_id)
        .bind(space.created_at)
        .execute(&mut *conn)
        .await?;
    }
    for record in &plan.records {
        insert_record(conn, record).await?;
    }
    for link in &plan.links {
        sqlx::query(
            "INSERT INTO record_links (source_id, target_id, kind, created_at) \
             VALUES ($1, $2, 'derived_from', $3) ON CONFLICT DO NOTHING",
        )
        .bind(&link.source_id)
        .bind(&link.target_id)
        .bind(link.created_at)
        .execute(&mut *conn)
        .await?;
    }
    for attestation in &plan.attestations {
        sqlx::query(
            "INSERT INTO attestations (record_id, user_id, verdict, note, environment, \
                                      evidence, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(&attestation.record_id)
        .bind(&attestation.user_id)
        .bind(attestation.verdict.as_str())
        .bind(&attestation.note)
        .bind(&attestation.environment)
        .bind(&attestation.evidence)
        .bind(attestation.created_at)
        .bind(attestation.updated_at)
        .execute(&mut *conn)
        .await?;
    }
    for event in &plan.events {
        sqlx::query(
            "INSERT INTO attestation_events (record_id, user_id, verdict, note, \
                                             environment, evidence, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(&event.record_id)
        .bind(&event.user_id)
        .bind(event.verdict.as_str())
        .bind(&event.note)
        .bind(&event.environment)
        .bind(&event.evidence)
        .bind(event.created_at)
        .execute(&mut *conn)
        .await?;
    }

    import_api_keys(conn, plan, v1_key_secret, v2_secret_key).await
}

async fn insert_record(conn: &mut PgConnection, record: &PlannedRecord) -> Result<()> {
    let steps = serde_json::to_value(&record.content.steps)?;
    let evidence = serde_json::to_value(&record.content.evidence)?;
    let environment = serde_json::Value::Object(record.content.environment.clone());
    let target = record.content.target.as_ref();

    sqlx::query(
        "INSERT INTO records (id, space_id, author_id, credential_id, client, status, \
                              title, summary, outcome, applicable_if, not_applicable_if, \
                              steps, evidence, tags, target_product, target_component, \
                              environment, extra, size_bytes, content_hash, search_text, \
                              embedding, embedding_model, embedding_hash, publish_at, \
                              published_at, created_at, updated_at) \
         VALUES ($1,$2,$3,$4,NULL,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,NULL,$23,$24,$25,$25)",
    )
    .bind(&record.id)
    .bind(&record.space_id)
    .bind(&record.author_id)
    .bind(&record.credential_id)
    .bind(record.status)
    .bind(&record.content.title)
    .bind(&record.content.summary)
    .bind(record.content.outcome.as_str())
    .bind(&record.content.applicable_if)
    .bind(&record.content.not_applicable_if)
    .bind(steps)
    .bind(evidence)
    .bind(&record.content.tags)
    .bind(target.map(|target| target.product.clone()))
    .bind(target.and_then(|target| target.component.clone()))
    .bind(environment)
    .bind(&record.extra)
    .bind(record.size_bytes as i32)
    .bind(&record.content_hash)
    .bind(&record.search_text)
    .bind(record.embedding.clone())
    .bind(&record.embedding_model)
    .bind(record.publish_at)
    .bind(record.published_at)
    .bind(record.created_at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn import_api_keys(
    conn: &mut PgConnection,
    plan: &Plan,
    v1_key_secret: Option<&str>,
    v2_secret_key: Option<&[u8; 32]>,
) -> Result<ApiKeyResult> {
    let mut result = ApiKeyResult::default();
    if plan.active_api_keys.is_empty() {
        return Ok(result);
    }
    let Some(v1_secret) = v1_key_secret.filter(|value| !value.trim().is_empty()) else {
        result.skipped = plan
            .active_api_keys
            .iter()
            .map(|key| SkippedApiKey {
                key_id: key.key_id.clone(),
                reason: "v1 API key encryption secret is not configured".to_owned(),
            })
            .collect();
        return Ok(result);
    };
    let Some(v2_secret_key) = v2_secret_key else {
        anyhow::bail!("MA3_SECRET_KEY is required to migrate API keys");
    };
    let fernet = fernet_for(v1_secret)?;

    for key in &plan.active_api_keys {
        let Some(ciphertext) = key
            .key_ciphertext
            .as_deref()
            .filter(|value| !value.is_empty())
        else {
            result.skipped.push(SkippedApiKey {
                key_id: key.key_id.clone(),
                reason: "v1 key has no ciphertext".to_owned(),
            });
            continue;
        };
        let plaintext = match fernet.decrypt(ciphertext) {
            Ok(plaintext) => plaintext,
            Err(error) => {
                result.skipped.push(SkippedApiKey {
                    key_id: key.key_id.clone(),
                    reason: format!("cannot decrypt v1 ciphertext: {error}"),
                });
                continue;
            }
        };
        let plaintext_text = match String::from_utf8(plaintext.clone()) {
            Ok(text) => text,
            Err(_) => {
                result.skipped.push(SkippedApiKey {
                    key_id: key.key_id.clone(),
                    reason: "decrypted v1 key is not UTF-8".to_owned(),
                });
                continue;
            }
        };
        if sha256_hex(&plaintext_text) != key.key_hash {
            result.skipped.push(SkippedApiKey {
                key_id: key.key_id.clone(),
                reason: "decrypted key does not match v1 key_hash".to_owned(),
            });
            continue;
        }
        let prefix = key
            .key_prefix
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| plaintext_text.chars().take(12).collect());
        let ciphertext = encrypt_secret(v2_secret_key, &plaintext)
            .context("cannot re-encrypt API key with MA3_SECRET_KEY")?;
        sqlx::query(
            "INSERT INTO api_keys (id, user_id, name, prefix, secret_hash, \
                                   secret_ciphertext, read_only, default_space_id, \
                                   space_ids, expires_at, last_used_at, created_at) \
             VALUES ($1,$2,$3,$4,$5,$6,false, \
                     (SELECT id FROM spaces WHERE kind = 'personal' AND owner_user_id = $2), \
                     NULL,$7,$8,$9)",
        )
        .bind(&key.key_id)
        .bind(&key.principal_id)
        .bind(&key.label)
        .bind(prefix)
        .bind(&key.key_hash)
        .bind(ciphertext)
        .bind(key.expires_at)
        .bind(key.last_used_at)
        .bind(key.created_at)
        .execute(&mut *conn)
        .await?;
        result.migrated += 1;
    }
    Ok(result)
}

fn fernet_for(secret: &str) -> Result<Fernet> {
    let digest = Sha256::digest(secret.as_bytes());
    let key = URL_SAFE.encode(digest);
    Fernet::new(&key).context("invalid v1 Fernet key material")
}
