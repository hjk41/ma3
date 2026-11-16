use std::collections::HashSet;
use std::time::Duration;

use chrono::Utc;
use ma3_store::repo::jobs;
use serde_json::json;
use sqlx::PgPool;

#[derive(sqlx::FromRow)]
struct JobState {
    run_at: chrono::DateTime<Utc>,
    done_at: Option<chrono::DateTime<Utc>>,
    last_error: Option<String>,
    locked_until: Option<chrono::DateTime<Utc>>,
}

#[sqlx::test(migrations = false)]
async fn migration_creates_schema_tables_and_bookkeeping(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();

    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'ma3v2' AND table_type = 'BASE TABLE' \
         ORDER BY table_name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();

    let expected = vec![
        "_sqlx_migrations",
        "abuse_signals",
        "admin_audit",
        "api_keys",
        "attestation_events",
        "attestations",
        "email_verifications",
        "feedback",
        "flags",
        "identities",
        "jobs",
        "local_passwords",
        "metrics_daily",
        "oauth_codes",
        "oauth_grants",
        "oauth_tokens",
        "org_invites",
        "org_members",
        "org_usage_daily",
        "orgs",
        "payment_events",
        "payment_orders",
        "rate_counters",
        "record_links",
        "records",
        "search_judgments",
        "search_lab_cases",
        "search_lab_issue_cases",
        "search_lab_issues",
        "search_lab_reports",
        "search_logs",
        "sessions",
        "spaces",
        "subscriptions",
        "usage_events",
        "users",
        "write_idempotency",
    ];
    assert_eq!(tables, expected);

    let views: Vec<String> = sqlx::query_scalar(
        "SELECT matviewname::text FROM pg_matviews WHERE schemaname = 'ma3v2' ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(views, vec!["user_reputation"]);

    let commons_kind: String =
        sqlx::query_scalar("SELECT kind::text FROM spaces WHERE id = 'commons'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(commons_kind, "commons");

    let public_tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_type = 'BASE TABLE'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(public_tables, 0, "v2 must not create tables in public");

    let extensions: Vec<String> = sqlx::query_scalar(
        "SELECT extname::text FROM pg_extension WHERE extname IN ('vector','pg_trgm','citext') ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(extensions, vec!["citext", "pg_trgm", "vector"]);
}

#[sqlx::test(migrations = false)]
async fn check_constraints_reject_invalid_rows(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();

    sqlx::query(
        "INSERT INTO users (id, public_id, display_name) \
         VALUES ('user:test', 'u_test0000000', 'Tester')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let draft = sqlx::query(
        "INSERT INTO records \
         (id, space_id, author_id, status, title, summary, outcome, size_bytes, content_hash, search_text) \
         VALUES ('vk_draft', 'commons', 'user:test', 'draft', 't', 's', 'info', 1, 'h', 's')",
    )
    .execute(&pool)
    .await;
    assert!(draft.is_err(), "status='draft' must violate the CHECK");

    let bad_outcome = sqlx::query(
        "INSERT INTO records \
         (id, space_id, author_id, status, title, summary, outcome, size_bytes, content_hash, search_text) \
         VALUES ('vk_outcome', 'commons', 'user:test', 'published', 't', 's', 'success', 1, 'h', 's')",
    )
    .execute(&pool)
    .await;
    assert!(
        bad_outcome.is_err(),
        "outcome='success' must violate the CHECK"
    );

    let second_commons =
        sqlx::query("INSERT INTO spaces (id, kind) VALUES ('commons2', 'commons')")
            .execute(&pool)
            .await;
    assert!(second_commons.is_err(), "only one commons space is allowed");

    let ownerless_personal =
        sqlx::query("INSERT INTO spaces (id, kind) VALUES ('sp_bad', 'personal')")
            .execute(&pool)
            .await;
    assert!(
        ownerless_personal.is_err(),
        "personal space without owner must violate the CHECK"
    );
}

#[sqlx::test(migrations = false)]
async fn enqueue_honours_dedupe_key(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();

    let first = jobs::enqueue(&pool, "test", json!({"n": 1}), None, Some("dedupe-1"))
        .await
        .unwrap();
    assert!(first.is_some());

    let second = jobs::enqueue(&pool, "test", json!({"n": 2}), None, Some("dedupe-1"))
        .await
        .unwrap();
    assert!(
        second.is_none(),
        "second enqueue with the same key must be ignored"
    );

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[sqlx::test(migrations = false)]
async fn concurrent_claims_are_disjoint_and_complete(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();

    for _ in 0..20 {
        jobs::enqueue(&pool, "test", json!({}), None, None)
            .await
            .unwrap()
            .unwrap();
    }

    let p1 = pool.clone();
    let p2 = pool.clone();
    let h1 = tokio::spawn(async move {
        let mut claimed = Vec::new();
        loop {
            let batch = jobs::claim(&p1, "worker-1", 5, Duration::from_secs(60))
                .await
                .unwrap();
            if batch.is_empty() {
                break;
            }
            claimed.extend(batch.into_iter().map(|job| job.id));
        }
        claimed
    });
    let h2 = tokio::spawn(async move {
        let mut claimed = Vec::new();
        loop {
            let batch = jobs::claim(&p2, "worker-2", 5, Duration::from_secs(60))
                .await
                .unwrap();
            if batch.is_empty() {
                break;
            }
            claimed.extend(batch.into_iter().map(|job| job.id));
        }
        claimed
    });

    let mut all = h1.await.unwrap();
    all.extend(h2.await.unwrap());
    let total = all.len();
    let unique: HashSet<i64> = all.into_iter().collect();

    assert_eq!(unique.len(), 20, "claims must cover all jobs exactly once");
    assert_eq!(total, 20, "no job may be claimed twice");
}

#[sqlx::test(migrations = false)]
async fn expired_lease_is_reclaimable(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();

    let id = jobs::enqueue(&pool, "test", json!({}), None, None)
        .await
        .unwrap()
        .unwrap();

    let first = jobs::claim(&pool, "worker-1", 1, Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].id, id);

    let second = jobs::claim(&pool, "worker-2", 1, Duration::from_secs(60))
        .await
        .unwrap();
    assert!(second.is_empty(), "an active lease must not be stolen");

    sqlx::query("UPDATE jobs SET locked_until = now() - interval '1 second' WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();

    let reclaimed = jobs::claim(&pool, "worker-2", 1, Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(reclaimed.len(), 1);
    assert_eq!(reclaimed[0].id, id);
    assert_eq!(reclaimed[0].attempts, 2);
}

#[sqlx::test(migrations = false)]
async fn fail_sets_future_run_at_and_marks_dead_at_max_attempts(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();

    let id = jobs::enqueue(&pool, "test", json!({}), None, None)
        .await
        .unwrap()
        .unwrap();

    let claimed = jobs::claim(&pool, "worker-1", 1, Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(claimed[0].attempts, 1);

    jobs::fail(&pool, id, "boom", Duration::from_secs(60))
        .await
        .unwrap();

    let state: JobState =
        sqlx::query_as("SELECT run_at, done_at, last_error, locked_until FROM jobs WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();

    assert!(
        state.run_at > Utc::now(),
        "backoff must move run_at into the future"
    );
    assert!(state.done_at.is_none());
    assert_eq!(state.last_error.as_deref(), Some("boom"));
    assert!(state.locked_until.is_none());

    sqlx::query(
        "UPDATE jobs SET max_attempts = 1, run_at = now(), last_error = NULL WHERE id = $1",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();

    let claimed = jobs::claim(&pool, "worker-2", 1, Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(claimed[0].id, id);
    assert_eq!(claimed[0].attempts, 2);

    jobs::fail(&pool, id, "dead", Duration::from_secs(60))
        .await
        .unwrap();

    let (done_at, last_error): (Option<chrono::DateTime<Utc>>, Option<String>) =
        sqlx::query_as("SELECT done_at, last_error FROM jobs WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(done_at.is_some(), "job must be dead after max attempts");
    assert_eq!(last_error.as_deref(), Some("dead"));
}

#[sqlx::test(migrations = false)]
async fn default_space_migration_backfills_existing_api_keys(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();

    // Simulate a database that stopped before 0003.
    sqlx::query("ALTER TABLE api_keys DROP COLUMN default_space_id")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE oauth_grants DROP COLUMN default_space_id")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE users DROP COLUMN default_space_notice_pending")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE users DROP COLUMN default_space_id")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 3")
        .execute(&pool)
        .await
        .unwrap();

    sqlx::query(
        "INSERT INTO users (id, public_id, display_name) \
         VALUES ('user:old', 'u_old00000000', 'Old')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO spaces (id, kind, owner_user_id) VALUES ('sp_old', 'personal', 'user:old')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO api_keys (id, user_id, name, prefix, secret_hash, secret_ciphertext) \
         VALUES ('key_old', 'user:old', 'old', 'ma3k_old…', 'hash', $1)",
    )
    .bind(b"ciphertext".as_slice())
    .execute(&pool)
    .await
    .unwrap();

    ma3_store::migrate(&pool).await.unwrap();

    let default: Option<String> =
        sqlx::query_scalar("SELECT default_space_id FROM api_keys WHERE id = 'key_old'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(default.as_deref(), Some("sp_old"));
    let (user_default, pending): (Option<String>, bool) = sqlx::query_as(
        "SELECT default_space_id, default_space_notice_pending FROM users WHERE id = 'user:old'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(user_default, None);
    assert!(!pending);
}

#[sqlx::test(migrations = false)]
async fn claim_kinds_skips_unknown_job_kinds(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    jobs::enqueue(
        &pool,
        "only_new_release_knows",
        serde_json::json!({}),
        None,
        None,
    )
    .await
    .unwrap();
    jobs::enqueue(&pool, "known", serde_json::json!({}), None, None)
        .await
        .unwrap();
    let kinds = vec!["known".to_owned()];
    let claimed = jobs::claim_kinds(
        &pool,
        "old-release",
        10,
        Duration::from_secs(60),
        Some(&kinds),
    )
    .await
    .unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].kind, "known");
    let all = jobs::claim(&pool, "new-release", 10, Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].kind, "only_new_release_knows");
    assert_eq!(all[0].attempts, 1);
}

#[sqlx::test(migrations = false)]
async fn public_id_migration_backfills_unique_ids_and_resets_leaky_display_names(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    // Recreate the pre-0009 shape so the migration file itself can run.
    sqlx::query(
        "ALTER TABLE users DROP COLUMN public_id, \
         ADD COLUMN handle citext NOT NULL UNIQUE, ADD COLUMN handle_changed_at timestamptz",
    )
    .execute(&pool)
    .await
    .unwrap();

    for (id, handle, display_name) in [
        ("user:email", "emailuser", "person@example.com"),
        ("user:subject", "subjectuser", "subject-123"),
        ("user:local", "localuser", "localuser"),
    ] {
        sqlx::query("INSERT INTO users (id, handle, display_name) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(handle)
            .bind(display_name)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO identities (provider, subject, user_id) \
         VALUES ('authing', 'subject-123', 'user:subject')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO identities (provider, subject, user_id) \
         VALUES ('local', 'localuser', 'user:local')",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::raw_sql(include_str!("../migrations/0009_public_id.sql"))
        .execute(&pool)
        .await
        .unwrap();

    let rows: Vec<(String, String, String)> =
        sqlx::query_as("SELECT id, public_id, display_name FROM users ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(rows.len(), 3);
    for (_, public_id, _) in &rows {
        assert!(public_id.starts_with("u_"), "public id: {public_id}");
        assert_eq!(public_id.len(), 14);
    }
    let handle_columns: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns \
         WHERE table_schema = 'ma3v2' AND table_name = 'users' AND column_name LIKE 'handle%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(handle_columns, 0, "handle columns are dropped");
    let ids: HashSet<&String> = rows.iter().map(|row| &row.1).collect();
    assert_eq!(ids.len(), 3, "public ids are unique");

    let by_id: std::collections::HashMap<&str, (&str, &str)> = rows
        .iter()
        .map(|(id, public_id, display_name)| {
            (id.as_str(), (public_id.as_str(), display_name.as_str()))
        })
        .collect();
    assert_eq!(by_id["user:email"].1, by_id["user:email"].0);
    assert_eq!(by_id["user:subject"].1, by_id["user:subject"].0);
    assert_eq!(by_id["user:local"].1, "localuser");
}

#[sqlx::test(migrations = false)]
async fn usage_event_purge_keeps_four_hundred_days(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let now = Utc::now();
    for (age_days, user) in [(401_i64, "user:old"), (399, "user:new")] {
        ma3_store::repo::usage_events::insert(
            &pool,
            &ma3_store::repo::usage_events::NewUsageEvent {
                user_id: user,
                credential_id: None,
                source: "mcp",
                kind: "search",
                search_id: None,
                inferred: false,
                record_id: None,
                rank: None,
                tool: None,
                error_code: None,
                detail: None,
                client: None,
                created_at: now - chrono::Duration::days(age_days),
            },
        )
        .await
        .unwrap();
    }

    let deleted = ma3_store::repo::usage_events::purge(&pool, chrono::Duration::days(400))
        .await
        .unwrap();
    assert_eq!(deleted, 1);
    let remaining: Vec<String> =
        sqlx::query_scalar("SELECT user_id FROM usage_events ORDER BY user_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(remaining, vec!["user:new"]);
}

#[sqlx::test(migrations = false)]
async fn search_lab_migration_backfills_old_judgments_conservatively(pool: PgPool) {
    let mut tx = pool.begin().await.unwrap();
    for sql in [
        include_str!("../migrations/0001_init.sql"),
        include_str!("../migrations/0002_idempotency.sql"),
        include_str!("../migrations/0003_default_space.sql"),
        include_str!("../migrations/0004_billing.sql"),
        include_str!("../migrations/0005_billing_security.sql"),
        include_str!("../migrations/0006_usage.sql"),
        include_str!("../migrations/0007_email_verification.sql"),
        include_str!("../migrations/0008_search_judgments.sql"),
        include_str!("../migrations/0009_public_id.sql"),
        include_str!("../migrations/0010_feedback_loop.sql"),
    ] {
        sqlx::raw_sql(sql).execute(&mut *tx).await.unwrap();
    }

    sqlx::query(
        "INSERT INTO users (id, public_id, display_name) \
         VALUES ('user:legacy', 'u_legacy000000', 'Legacy judge')",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    for (id, query, relevance) in [
        ("judg_legacy_zero", "legacy zero only", 0),
        ("judg_legacy_positive", "legacy positive", 3),
    ] {
        sqlx::query(
            "INSERT INTO search_judgments \
             (id, query, record_id, relevance, created_by) \
             VALUES ($1, $2, 'vk_legacy_record', $3, 'user:legacy')",
        )
        .bind(id)
        .bind(query)
        .bind(relevance)
        .execute(&mut *tx)
        .await
        .unwrap();
    }

    sqlx::raw_sql(include_str!("../migrations/0011_search_lab_cases.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();

    let cases: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT query, expectation, count(*) OVER (PARTITION BY query) \
         FROM search_lab_cases ORDER BY query",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        cases,
        vec![
            ("legacy positive".to_owned(), "unreviewed".to_owned(), 1),
            ("legacy zero only".to_owned(), "unreviewed".to_owned(), 1),
        ],
        "old queries are imported as unreviewed, never as confirmed no-match"
    );

    let orphaned: i64 =
        sqlx::query_scalar("SELECT count(*) FROM search_judgments WHERE case_id IS NULL")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(orphaned, 0, "every old label is attached to a case");

    let duplicate = sqlx::query(
        "INSERT INTO search_judgments \
         (id, case_id, query, record_id, relevance, created_by) \
         SELECT 'judg_duplicate', case_id, query, record_id, 1, created_by \
         FROM search_judgments WHERE id = 'judg_legacy_zero'",
    )
    .execute(&mut *tx)
    .await;
    assert!(
        duplicate.is_err(),
        "unique (case_id, record_id) must prevent ambiguous labels"
    );
    tx.rollback().await.unwrap();
}
