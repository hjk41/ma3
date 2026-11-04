//! Schema bootstrap compatible with the existing Python application.
//!
//! `CREATE TABLE IF NOT EXISTS` plus targeted `ADD COLUMN` keeps existing SQLite
//! and PostgreSQL installations working in place. New vector storage and batch
//! migration tables are additive and never alter `record_embeddings`.
use crate::config::DEFAULT_PLAN_RPM;
use crate::database::Database;
use anyhow::Result;
use sqlx::Row;

pub const DEFAULT_ORG_ID: &str = "org_default";
pub const DEFAULT_LIBRARY_ID: &str = "lib_default";

async fn run(db: &Database, sql: &str) -> Result<()> {
    sqlx::query(sql).execute(&db.pool).await?;
    Ok(())
}

pub async fn initialize(db: &Database) -> Result<()> {
    let json = db.json_type();
    let blob = db.blob_type();

    run(db, "CREATE TABLE IF NOT EXISTS organizations (id TEXT PRIMARY KEY, name TEXT NOT NULL)").await?;
    run(
        db,
        "CREATE TABLE IF NOT EXISTS libraries (
           id TEXT PRIMARY KEY,
           org_id TEXT NOT NULL,
           name TEXT NOT NULL,
           visibility TEXT NOT NULL DEFAULT 'private',
           kind TEXT NOT NULL DEFAULT 'custom',
           owner_principal_id TEXT
         )",
    )
    .await?;
    run(
        db,
        "CREATE TABLE IF NOT EXISTS cases (
           id TEXT PRIMARY KEY,
           library_id TEXT NOT NULL,
           title TEXT NOT NULL,
           created_at TEXT NOT NULL
         )",
    )
    .await?;
    run(
        db,
        &format!(
            "CREATE TABLE IF NOT EXISTS records (
               id TEXT PRIMARY KEY,
               library_id TEXT NOT NULL,
               case_id TEXT,
               status TEXT NOT NULL,
               problem TEXT NOT NULL,
               outcome TEXT NOT NULL,
               result_summary TEXT NOT NULL,
               payload_json {json},
               created_by TEXT,
               created_at TEXT NOT NULL
             )"
        ),
    )
    .await?;
    run(db, "CREATE TABLE IF NOT EXISTS principals (id TEXT PRIMARY KEY, kind TEXT NOT NULL, display_name TEXT NOT NULL, created_at TEXT NOT NULL)").await?;
    run(
        db,
        "CREATE TABLE IF NOT EXISTS record_feedback (
           record_id TEXT NOT NULL,
           principal_id TEXT NOT NULL,
           vote INTEGER NOT NULL,
           created_at TEXT NOT NULL,
           updated_at TEXT NOT NULL,
           PRIMARY KEY (record_id, principal_id),
           CHECK (vote IN (1, -1))
         )",
    )
    .await?;
    run(
        db,
        "CREATE TABLE IF NOT EXISTS record_relations (
           source_id TEXT NOT NULL,
           target_id TEXT NOT NULL,
           relation_type TEXT NOT NULL,
           created_at TEXT NOT NULL,
           PRIMARY KEY (source_id, target_id, relation_type)
         )",
    )
    .await?;
    run(
        db,
        &format!(
            "CREATE TABLE IF NOT EXISTS record_embeddings (
               record_id TEXT PRIMARY KEY,
               embedding {blob},
               model TEXT NOT NULL,
               created_at TEXT NOT NULL
             )"
        ),
    )
    .await?;
    run(
        db,
        &format!(
            "CREATE TABLE IF NOT EXISTS record_search_index (
               record_id TEXT PRIMARY KEY,
               library_id TEXT,
               status TEXT NOT NULL,
               created_by TEXT,
               search_text TEXT NOT NULL DEFAULT '',
               tags_text TEXT NOT NULL DEFAULT '',
               updated_at TEXT NOT NULL
             )"
        ),
    )
    .await?;
    run(
        db,
        "CREATE TABLE IF NOT EXISTS plans (
           code TEXT PRIMARY KEY,
           scope TEXT NOT NULL,
           allow_readonly_grants INTEGER NOT NULL DEFAULT 0,
           max_libraries INTEGER NOT NULL,
           storage_bytes_per_library BIGINT NOT NULL DEFAULT 0,
           storage_bytes_total BIGINT NOT NULL DEFAULT 0,
           read_units_per_month INTEGER NOT NULL DEFAULT 0,
           included_seats INTEGER NOT NULL,
           max_keys INTEGER NOT NULL DEFAULT 0,
           requests_per_minute INTEGER NOT NULL DEFAULT 0,
           rpm INTEGER NOT NULL DEFAULT 0
         )",
    )
    .await?;
    run(db, "CREATE TABLE IF NOT EXISTS usage_events (id TEXT PRIMARY KEY, billing_account_id TEXT NOT NULL, tool_name TEXT NOT NULL, units INTEGER NOT NULL, records_returned INTEGER NOT NULL, status_code INTEGER NOT NULL, created_at TEXT NOT NULL)").await?;
    run(db, "CREATE TABLE IF NOT EXISTS usage_monthly (billing_account_id TEXT NOT NULL, period_start TEXT NOT NULL, read_units BIGINT NOT NULL DEFAULT 0, PRIMARY KEY (billing_account_id, period_start))").await?;
    run(db, "CREATE TABLE IF NOT EXISTS billing_grace_notifications (billing_account_id TEXT NOT NULL, kind TEXT NOT NULL, grace_day TEXT NOT NULL, created_at TEXT NOT NULL, PRIMARY KEY (billing_account_id, kind, grace_day))").await?;
    run(db, "CREATE TABLE IF NOT EXISTS billing_accounts (id TEXT PRIMARY KEY, owner_type TEXT NOT NULL, owner_id TEXT NOT NULL, plan_code TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active', current_period_start TEXT NOT NULL, current_period_end TEXT NOT NULL, provider TEXT, provider_customer_id TEXT, provider_subscription_id TEXT, created_at TEXT NOT NULL, UNIQUE(owner_type, owner_id))").await?;
    run(db, "CREATE TABLE IF NOT EXISTS quota_overrides (billing_account_id TEXT NOT NULL, quota_key TEXT NOT NULL, value BIGINT NOT NULL, reason TEXT, expires_at TEXT, PRIMARY KEY (billing_account_id, quota_key))").await?;
    run(db, "CREATE TABLE IF NOT EXISTS billing_events (id TEXT PRIMARY KEY, provider TEXT, provider_event_id TEXT, type TEXT NOT NULL, billing_account_id TEXT, payload_json TEXT, processed_at TEXT, created_at TEXT NOT NULL)").await?;
    run(db, "CREATE TABLE IF NOT EXISTS local_accounts (username TEXT PRIMARY KEY, password_hash TEXT NOT NULL, principal_id TEXT NOT NULL UNIQUE, is_admin INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL)").await?;
    run(db, "CREATE TABLE IF NOT EXISTS instance_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT NOT NULL)").await?;
    run(db, "CREATE TABLE IF NOT EXISTS org_members (org_id TEXT NOT NULL, principal_id TEXT NOT NULL, role TEXT NOT NULL CHECK (role IN ('admin','member')), seat_status TEXT NOT NULL DEFAULT 'active' CHECK (seat_status IN ('active','pending','removed')), joined_at TEXT NOT NULL, alias TEXT, PRIMARY KEY (org_id, principal_id))").await?;
    run(db, "CREATE TABLE IF NOT EXISTS org_invites (id TEXT PRIMARY KEY, org_id TEXT NOT NULL, token_hash TEXT NOT NULL UNIQUE, role TEXT NOT NULL DEFAULT 'member' CHECK (role IN ('admin','member')), member_alias TEXT, max_uses INTEGER NOT NULL DEFAULT 1, uses_count INTEGER NOT NULL DEFAULT 0, created_by TEXT NOT NULL, created_at TEXT NOT NULL, expires_at TEXT, revoked_at TEXT, last_redeemed_at TEXT, last_redeemed_by TEXT)").await?;
    run(db, "CREATE TABLE IF NOT EXISTS org_invite_redemptions (invite_id TEXT NOT NULL, principal_id TEXT NOT NULL, redeemed_at TEXT NOT NULL, PRIMARY KEY (invite_id, principal_id))").await?;
    run(db, "CREATE TABLE IF NOT EXISTS library_grants (library_id TEXT NOT NULL, principal_id TEXT NOT NULL, role TEXT NOT NULL CHECK (role IN ('reader','writer','maintainer')), created_at TEXT NOT NULL, created_by TEXT, PRIMARY KEY (library_id, principal_id))").await?;
    run(db, "CREATE TABLE IF NOT EXISTS write_audit_log (id TEXT PRIMARY KEY, record_id TEXT NOT NULL, library_id TEXT NOT NULL, principal_id TEXT NOT NULL, api_key_id TEXT NOT NULL, report_kind TEXT NOT NULL, confirmation TEXT NOT NULL, created_at TEXT NOT NULL)").await?;
    run(db, "CREATE TABLE IF NOT EXISTS record_deletions (record_id TEXT PRIMARY KEY, library_id TEXT NOT NULL, deleted_by TEXT NOT NULL, deleted_at TEXT NOT NULL)").await?;
    run(db, "CREATE TABLE IF NOT EXISTS report_idempotency (idempotency_key TEXT NOT NULL, principal_id TEXT NOT NULL, record_id TEXT NOT NULL, payload_hash TEXT NOT NULL, created_at TEXT NOT NULL, PRIMARY KEY (idempotency_key, principal_id))").await?;
    run(db, "CREATE TABLE IF NOT EXISTS api_keys (key_id TEXT PRIMARY KEY, key_hash TEXT NOT NULL UNIQUE, principal_id TEXT NOT NULL, label TEXT NOT NULL DEFAULT '', created_at TEXT NOT NULL, created_by TEXT, last_used_at TEXT, expires_at TEXT, revoked_at TEXT)").await?;
    run(db, "CREATE TABLE IF NOT EXISTS api_key_grants (key_id TEXT NOT NULL, library_id TEXT NOT NULL, role TEXT NOT NULL, PRIMARY KEY (key_id, library_id))").await?;
    run(db, "CREATE TABLE IF NOT EXISTS mcp_oauth_tokens (token_id TEXT PRIMARY KEY, token_hash TEXT NOT NULL UNIQUE, principal_id TEXT NOT NULL, resource TEXT NOT NULL, scope TEXT NOT NULL DEFAULT '', client_id TEXT NOT NULL DEFAULT '', expires_at TEXT NOT NULL, created_at TEXT NOT NULL, revoked_at TEXT)").await?;
    run(db, "CREATE TABLE IF NOT EXISTS mcp_oauth_auth_codes (code_id TEXT PRIMARY KEY, code_hash TEXT NOT NULL UNIQUE, principal_id TEXT NOT NULL, client_id TEXT NOT NULL, redirect_uri TEXT NOT NULL, code_challenge TEXT NOT NULL, code_challenge_method TEXT NOT NULL DEFAULT 'S256', resource TEXT NOT NULL, scope TEXT NOT NULL DEFAULT '', expires_at TEXT NOT NULL, created_at TEXT NOT NULL, consumed_at TEXT)").await?;
    run(db, "CREATE TABLE IF NOT EXISTS portal_sessions (session_id TEXT PRIMARY KEY, principal_id TEXT NOT NULL, csrf_token TEXT NOT NULL, created_at TEXT NOT NULL, expires_at TEXT NOT NULL, revoked_at TEXT)").await?;
    run(db, "CREATE TABLE IF NOT EXISTS metrics_counters (name TEXT NOT NULL, labels TEXT NOT NULL, value BIGINT NOT NULL DEFAULT 0, updated_at TEXT NOT NULL, PRIMARY KEY (name, labels))").await?;

    // Columns added by later Python migrations.
    for (table, column, definition) in [
        ("records", "created_by", "TEXT"),
        ("records", "trashed_at", "TEXT"),
        ("records", "publish_at", "TEXT"),
        ("libraries", "kind", "TEXT NOT NULL DEFAULT 'custom'"),
        ("libraries", "owner_principal_id", "TEXT"),
        ("libraries", "active_record_count", "INTEGER NOT NULL DEFAULT 0"),
        ("libraries", "storage_bytes", "BIGINT NOT NULL DEFAULT 0"),
        ("libraries", "deletion_protection", "INTEGER NOT NULL DEFAULT 0"),
        ("libraries", "retention_days", "INTEGER NOT NULL DEFAULT 30"),
        ("libraries", "write_buffer_hours", "INTEGER NOT NULL DEFAULT 24"),
        ("principals", "display_name_locked", "INTEGER NOT NULL DEFAULT 0"),
        ("principals", "plan_code", "TEXT NOT NULL DEFAULT 'free'"),
        ("principals", "sso_user", "TEXT"),
        ("record_relations", "source_deleted", "INTEGER NOT NULL DEFAULT 0"),
        ("organizations", "kind", "TEXT NOT NULL DEFAULT 'custom'"),
        ("organizations", "owner_principal_id", "TEXT"),
        ("organizations", "billing_account_id", "TEXT"),
        ("record_embeddings", "library_id", "TEXT"),
        ("record_embeddings", "status", "TEXT NOT NULL DEFAULT 'active'"),
        ("record_embeddings", "created_by", "TEXT"),
        ("record_search_index", "created_by", "TEXT"),
        ("api_keys", "key_prefix", "TEXT"),
        ("api_keys", "key_ciphertext", "TEXT"),
        ("api_keys", "billing_account_id", "TEXT"),
        ("org_members", "alias", "TEXT"),
        ("org_invites", "member_alias", "TEXT"),
        ("plans", "rpm", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        db.add_column_if_missing(table, column, definition).await?;
    }

    for sql in [
        "CREATE INDEX IF NOT EXISTS idx_records_library_status ON records(library_id, status)",
        "CREATE INDEX IF NOT EXISTS idx_records_case ON records(case_id)",
        "CREATE INDEX IF NOT EXISTS idx_records_created_by ON records(created_by)",
        "CREATE INDEX IF NOT EXISTS idx_record_feedback_record ON record_feedback(record_id)",
        "CREATE INDEX IF NOT EXISTS idx_record_relations_target ON record_relations(target_id, relation_type)",
        "CREATE INDEX IF NOT EXISTS idx_record_search_visibility ON record_search_index(library_id, status, created_by)",
        "CREATE INDEX IF NOT EXISTS idx_record_embeddings_visibility ON record_embeddings(library_id, status, created_by)",
        "CREATE INDEX IF NOT EXISTS idx_usage_events_ba_created ON usage_events(billing_account_id, created_at)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_billing_events_provider_event ON billing_events(provider, provider_event_id) WHERE provider_event_id IS NOT NULL",
        "CREATE INDEX IF NOT EXISTS idx_local_accounts_principal ON local_accounts(principal_id)",
        "CREATE INDEX IF NOT EXISTS idx_org_members_principal ON org_members(principal_id, seat_status)",
        "CREATE INDEX IF NOT EXISTS idx_org_invites_org ON org_invites(org_id, revoked_at)",
        "CREATE INDEX IF NOT EXISTS idx_library_grants_principal ON library_grants(principal_id)",
        "CREATE INDEX IF NOT EXISTS idx_write_audit_principal ON write_audit_log(principal_id, created_at)",
        "CREATE INDEX IF NOT EXISTS idx_write_audit_record ON write_audit_log(record_id)",
        "CREATE INDEX IF NOT EXISTS idx_api_keys_hash ON api_keys(key_hash)",
        "CREATE INDEX IF NOT EXISTS idx_api_keys_principal ON api_keys(principal_id)",
        "CREATE INDEX IF NOT EXISTS idx_mcp_oauth_tokens_hash ON mcp_oauth_tokens(token_hash)",
        "CREATE INDEX IF NOT EXISTS idx_mcp_oauth_tokens_principal ON mcp_oauth_tokens(principal_id)",
        "CREATE INDEX IF NOT EXISTS idx_mcp_oauth_auth_codes_hash ON mcp_oauth_auth_codes(code_hash)",
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_libraries_personal_owner ON libraries(owner_principal_id) WHERE kind='personal' AND owner_principal_id IS NOT NULL",
    ] {
        run(db, sql).await?;
    }

    if db.backend == crate::database::Backend::Postgres {
        db.add_column_if_missing("record_search_index", "search_tsv", "TSVECTOR")
            .await?;
        db.add_column_if_missing("record_search_index", "tags_tsv", "TSVECTOR")
            .await?;
        run(
            db,
            "CREATE INDEX IF NOT EXISTS idx_record_search_tsv ON record_search_index USING GIN(search_tsv)",
        )
        .await
        .ok();
    }

    // Additive versioned vector space: never mutate old record_embeddings.
    run(
        db,
        &format!(
            "CREATE TABLE IF NOT EXISTS embedding_spaces (
               id TEXT PRIMARY KEY,
               model TEXT NOT NULL,
               dimensions INTEGER NOT NULL,
               input_format TEXT NOT NULL,
               status TEXT NOT NULL DEFAULT 'building',
               activated_at TEXT,
               created_at TEXT NOT NULL,
               UNIQUE(model, dimensions, input_format)
             )"
        ),
    )
    .await?;
    run(
        db,
        &format!(
            "CREATE TABLE IF NOT EXISTS record_embeddings_versioned (
               record_id TEXT NOT NULL,
               model TEXT NOT NULL,
               dimensions INTEGER NOT NULL,
               input_format TEXT NOT NULL,
               content_hash TEXT NOT NULL,
               library_id TEXT,
               status TEXT NOT NULL DEFAULT 'active',
               created_by TEXT,
               embedding {blob},
               created_at TEXT NOT NULL,
               PRIMARY KEY (record_id, model, dimensions, input_format)
             )"
        ),
    )
    .await?;
    run(
        db,
        "CREATE INDEX IF NOT EXISTS idx_versioned_embeddings_space
           ON record_embeddings_versioned(model, dimensions, input_format, status)",
    )
    .await?;
    run(
        db,
        "CREATE TABLE IF NOT EXISTS embedding_migrations (
           id TEXT PRIMARY KEY,
           space_id TEXT NOT NULL,
           model TEXT NOT NULL,
           dimensions INTEGER NOT NULL,
           input_format TEXT NOT NULL,
           status TEXT NOT NULL DEFAULT 'planned',
           total_eligible INTEGER NOT NULL DEFAULT 0,
           completed INTEGER NOT NULL DEFAULT 0,
           failed INTEGER NOT NULL DEFAULT 0,
           created_at TEXT NOT NULL,
           updated_at TEXT NOT NULL
         )",
    )
    .await?;
    run(
        db,
        "CREATE TABLE IF NOT EXISTS embedding_batch_jobs (
           id TEXT PRIMARY KEY,
           migration_id TEXT NOT NULL,
           idempotency_key TEXT NOT NULL UNIQUE,
           provider_batch_id TEXT,
           input_file_id TEXT,
           output_file_id TEXT,
           error_file_id TEXT,
           status TEXT NOT NULL DEFAULT 'planned',
           expected_items INTEGER NOT NULL DEFAULT 0,
           completed_items INTEGER NOT NULL DEFAULT 0,
           error TEXT,
           created_at TEXT NOT NULL,
           updated_at TEXT NOT NULL,
           submitted_at TEXT,
           completed_at TEXT
         )",
    )
    .await?;
    run(
        db,
        "CREATE TABLE IF NOT EXISTS embedding_batch_items (
           job_id TEXT NOT NULL,
           custom_id TEXT NOT NULL,
           record_id TEXT NOT NULL,
           content_hash TEXT NOT NULL,
           document_index INTEGER NOT NULL,
           item_count INTEGER NOT NULL,
           status TEXT NOT NULL DEFAULT 'pending',
           error TEXT,
           created_at TEXT NOT NULL,
           updated_at TEXT NOT NULL,
           PRIMARY KEY (job_id, custom_id, record_id)
         )",
    )
    .await?;
    run(
        db,
        "CREATE INDEX IF NOT EXISTS idx_batch_items_record ON embedding_batch_items(record_id, content_hash)",
    )
    .await?;
    run(
        db,
        "CREATE TABLE IF NOT EXISTS embedding_outbox (
           id TEXT PRIMARY KEY,
           record_id TEXT NOT NULL UNIQUE,
           content_hash TEXT NOT NULL,
           operation TEXT NOT NULL DEFAULT 'upsert',
           status TEXT NOT NULL DEFAULT 'pending',
           attempts INTEGER NOT NULL DEFAULT 0,
           next_attempt_at TEXT,
           last_error TEXT,
           created_at TEXT NOT NULL,
           updated_at TEXT NOT NULL,
           lease_until TEXT,
           claimed_by TEXT
         )",
    )
    .await?;
    db.add_column_if_missing("embedding_outbox", "lease_until", "TEXT")
        .await?;
    db.add_column_if_missing("embedding_outbox", "claimed_by", "TEXT")
        .await?;
    run(
        db,
        "CREATE INDEX IF NOT EXISTS idx_embedding_outbox_pending ON embedding_outbox(status, next_attempt_at)",
    )
    .await?;

    seed(db).await?;
    Ok(())
}

async fn seed(db: &Database) -> Result<()> {
    // Use binds for the seed rows; keep DDL above dialect-free.
    sqlx::query(&db.sql("INSERT INTO organizations(id,name) VALUES (?,?) ON CONFLICT(id) DO NOTHING"))
        .bind(DEFAULT_ORG_ID)
        .bind("Default Organization")
        .execute(&db.pool)
        .await?;
    sqlx::query(&db.sql(
        "INSERT INTO libraries(id,org_id,name,visibility,kind) VALUES (?,?,?,?,?) ON CONFLICT(id) DO NOTHING",
    ))
    .bind(DEFAULT_LIBRARY_ID)
    .bind(DEFAULT_ORG_ID)
    .bind("Community Library")
    .bind("public")
    .bind("community")
    .execute(&db.pool)
    .await?;
    sqlx::query(&db.sql(
        "UPDATE libraries SET name=?, visibility=?, kind='community', owner_principal_id=NULL WHERE id=?",
    ))
    .bind("Community Library")
    .bind("public")
    .bind(DEFAULT_LIBRARY_ID)
    .execute(&db.pool)
    .await?;

    for &(code, rpm) in DEFAULT_PLAN_RPM {
        let row = match code {
            "free" => ("personal", 0, 1, 10 * 1024 * 1024i64, 10 * 1024 * 1024i64, 10_000, 1, 10),
            "pro" => ("personal", 1, 5, 100 * 1024 * 1024i64, 500 * 1024 * 1024i64, 100_000, 1, 50),
            "team_stub" => ("org", 1, 3, 0, 1024 * 1024 * 1024i64, 50_000, 3, 25),
            "team" => ("org", 1, 10, 0, 10 * 1024 * 1024 * 1024i64, 500_000, 5, 200),
            _ => continue,
        };
        sqlx::query(&db.sql(
            "INSERT INTO plans(code,scope,allow_readonly_grants,max_libraries,
               storage_bytes_per_library,storage_bytes_total,read_units_per_month,
               included_seats,max_keys,requests_per_minute,rpm)
             VALUES (?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(code) DO NOTHING",
        ))
        .bind(code)
        .bind(row.0)
        .bind(row.1)
        .bind(row.2)
        .bind(row.3)
        .bind(row.4)
        .bind(row.5)
        .bind(row.6)
        .bind(row.7)
        .bind(rpm as i64)
        .bind(rpm as i64)
        .execute(&db.pool)
        .await?;
        // Older installations have rpm=0 but a valid requests_per_minute.
        sqlx::query(&db.sql(
            "UPDATE plans SET rpm=requests_per_minute WHERE code=? AND rpm=0 AND requests_per_minute>0",
        ))
        .bind(code)
        .execute(&db.pool)
        .await?;
    }
    Ok(())
}

pub async fn get_setting(db: &Database, key: &str) -> Result<Option<String>> {
    let row = sqlx::query(&db.sql("SELECT value FROM instance_settings WHERE key=?"))
        .bind(key)
        .fetch_optional(&db.pool)
        .await?;
    Ok(row.and_then(|row| row.try_get::<String, _>("value").ok()))
}

pub async fn set_setting(db: &Database, key: &str, value: &str) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query(&db.sql(
        "INSERT INTO instance_settings(key,value,updated_at) VALUES (?,?,?)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
    ))
    .bind(key)
    .bind(value)
    .bind(now)
    .execute(&db.pool)
    .await?;
    Ok(())
}

pub async fn delete_setting(db: &Database, key: &str) -> Result<()> {
    sqlx::query(&db.sql("DELETE FROM instance_settings WHERE key=?"))
        .bind(key)
        .execute(&db.pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use secrecy::SecretString;

    #[tokio::test]
    async fn fresh_database_has_plans_and_default_library() {
        let db = Database::connect(&SecretString::from("sqlite::memory:".to_owned()))
            .await
            .unwrap();
        initialize(&db).await.unwrap();
        let rows = sqlx::query("SELECT code, rpm FROM plans ORDER BY code")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert_eq!(rows.len(), 4);
        let map: std::collections::BTreeMap<String, i64> = rows
            .iter()
            .map(|row| {
                (
                    row.try_get::<String, _>("code").unwrap(),
                    row.try_get::<i64, _>("rpm").unwrap(),
                )
            })
            .collect();
        assert_eq!(map["free"], 60);
        assert_eq!(map["pro"], 120);
        assert_eq!(map["team"], 300);
        assert_eq!(map["team_stub"], 120);
        let library: String = sqlx::query_scalar("SELECT name FROM libraries WHERE id='lib_default'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(library, "Community Library");
        let spaces: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embedding_spaces")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(spaces, 0);
    }

    #[tokio::test]
    async fn initialize_is_idempotent() {
        let db = Database::connect(&SecretString::from("sqlite::memory:".to_owned()))
            .await
            .unwrap();
        initialize(&db).await.unwrap();
        initialize(&db).await.unwrap();
        let orgs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM organizations")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(orgs, 1);
    }

    #[tokio::test]
    async fn settings_round_trip() {
        let db = Database::connect(&SecretString::from("sqlite::memory:".to_owned()))
            .await
            .unwrap();
        initialize(&db).await.unwrap();
        assert_eq!(get_setting(&db, "setup_complete").await.unwrap(), None);
        set_setting(&db, "setup_complete", "1").await.unwrap();
        assert_eq!(get_setting(&db, "setup_complete").await.unwrap().as_deref(), Some("1"));
        delete_setting(&db, "setup_complete").await.unwrap();
        assert_eq!(get_setting(&db, "setup_complete").await.unwrap(), None);
    }
}
