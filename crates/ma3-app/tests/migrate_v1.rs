use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE;
use chrono::{DateTime, Duration, Utc};
use fernet::Fernet;
use ma3_app::context::{AppConfig, AppCtx};
use ma3_app::crypto::{decrypt_secret, sha256_hex};
use ma3_app::migrate_v1::{self, MigrateOptions};
use ma3_app::ports::FixedClock;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

const V1_SECRET: &str = "v1-secret-for-tests";
const V2_SECRET: [u8; 32] = [9u8; 32];
const PLAINTEXT_KEY: &str = "ma3k_valid_plaintext_key_123456";

fn v1_fernet() -> Fernet {
    let digest = Sha256::digest(V1_SECRET.as_bytes());
    Fernet::new(&URL_SAFE.encode(digest)).expect("fernet key")
}

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-11-04T00:00:00Z")
        .expect("fixed time")
        .with_timezone(&Utc)
}

async fn setup(pool: &PgPool) -> AppCtx {
    ma3_store::migrate(pool).await.expect("v2 migrations");
    sqlx::raw_sql(include_str!("fixtures/v1_schema.sql"))
        .execute(pool)
        .await
        .expect("v1 schema");
    sqlx::raw_sql(include_str!("fixtures/v1_data.sql"))
        .execute(pool)
        .await
        .expect("v1 data");

    let ciphertext = v1_fernet().encrypt(PLAINTEXT_KEY.as_bytes());
    sqlx::query(
        "INSERT INTO public.api_keys \
         (key_id, key_hash, principal_id, label, created_at, key_prefix, key_ciphertext, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind("key_valid")
    .bind(sha256_hex(PLAINTEXT_KEY))
    .bind("user:alice")
    .bind("laptop")
    .bind("2025-02-01T00:00:00Z")
    .bind("ma3k_valid_p")
    .bind(ciphertext)
    .bind("2027-02-01T00:00:00Z")
    .execute(pool)
    .await
    .expect("valid key");

    sqlx::query(
        "INSERT INTO public.api_keys \
         (key_id, key_hash, principal_id, label, created_at, key_prefix, key_ciphertext, revoked_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind("key_revoked")
    .bind(sha256_hex("ma3k_revoked_plaintext"))
    .bind("user:alice")
    .bind("old")
    .bind("2025-03-01T00:00:00Z")
    .bind("ma3k_revoked")
    .bind(v1_fernet().encrypt(b"ma3k_revoked_plaintext"))
    .bind("2026-01-01T00:00:00Z")
    .execute(pool)
    .await
    .expect("revoked key");

    let mut config = AppConfig::for_tests();
    config.secret_key = Some(V2_SECRET);
    AppCtx::with_clock(pool.clone(), Arc::new(FixedClock::new(now()))).with_config(config)
}

fn options() -> MigrateOptions {
    MigrateOptions {
        v1_key_secret: Some(V1_SECRET.to_owned()),
        ..MigrateOptions::default()
    }
}

type RecordFields = (
    String,
    Vec<String>,
    Vec<String>,
    Vec<String>,
    Option<String>,
    Option<String>,
);

async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.expect(sql)
}

#[sqlx::test(migrations = false)]
async fn migrates_the_fixture_end_to_end(pool: PgPool) {
    let ctx = setup(&pool).await;
    let report = migrate_v1::run(&ctx, options()).await.expect("migration");
    assert!(
        report.passed(),
        "verification failed: {:#?}",
        report.verify.checks
    );

    assert_eq!(report.counts.v1_records, 19);
    assert_eq!(report.counts.records_migrated, 17);
    assert_eq!(report.counts.records_excluded_attestation_only, 2);
    assert_eq!(report.counts.records_pending, 1);
    assert_eq!(report.counts.tombstones_created, 1);
    assert_eq!(report.counts.links_kept, 3);
    assert_eq!(report.counts.links_added, 2);
    assert_eq!(report.counts.attestations, 5);
    assert_eq!(report.counts.attestation_events, 8);
    assert_eq!(report.api_keys.migrated, 1);

    // Users, public ids and the tombstone.
    let alice_public_id: String =
        sqlx::query_scalar("SELECT public_id FROM users WHERE id = 'user:alice'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(alice_public_id.starts_with("u_"));
    let (zhang_public_id, zhang_name): (String, String) =
        sqlx::query_as("SELECT public_id, display_name FROM users WHERE id = 'user:zhang'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(zhang_name, "张三");
    assert!(
        zhang_public_id.starts_with("u_"),
        "generated public id: {}",
        zhang_public_id
    );
    let (ghost_public_id, ghost_name): (String, String) =
        sqlx::query_as("SELECT public_id, display_name FROM users WHERE id = 'user:ghost'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(ghost_public_id.starts_with("u_"));
    assert_eq!(ghost_name, "deleted user");
    let identities = count(
        &pool,
        "SELECT count(*) FROM identities WHERE user_id = 'user:alice'",
    )
    .await;
    assert_eq!(identities, 2, "authing + local identity");
    let passwords = count(&pool, "SELECT count(*) FROM local_passwords").await;
    assert_eq!(passwords, 1);

    // Org, members and trial.
    let (slug, created_by, trial): (String, String, DateTime<Utc>) =
        sqlx::query_as("SELECT slug::text, created_by, trial_ends_at FROM orgs")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(slug, "houdu");
    assert_eq!(created_by, "user:alice");
    assert_eq!(trial, now() + Duration::days(14));
    let members: Vec<(String, String)> =
        sqlx::query_as("SELECT user_id, role FROM org_members ORDER BY user_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        members,
        vec![
            ("user:alice".to_owned(), "owner".to_owned()),
            ("user:bob".to_owned(), "member".to_owned())
        ]
    );

    // Spaces: personal + one merged org space + commons.
    assert_eq!(
        count(&pool, "SELECT count(*) FROM spaces WHERE kind = 'commons'").await,
        1
    );
    assert_eq!(
        count(&pool, "SELECT count(*) FROM spaces WHERE kind = 'personal'").await,
        4
    );
    assert_eq!(
        count(&pool, "SELECT count(*) FROM spaces WHERE kind = 'org'").await,
        1
    );
    let t1_space: String = sqlx::query_scalar("SELECT space_id FROM records WHERE id = 'vk_t1'")
        .fetch_one(&pool)
        .await
        .unwrap();
    let t1_owner: String = sqlx::query_scalar("SELECT owner_user_id FROM spaces WHERE id = $1")
        .bind(&t1_space)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(t1_owner, "user:alice");
    let team_space_kind: String =
        sqlx::query_scalar("SELECT space_id FROM records WHERE id = 'vk_v_other'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let kind: String = sqlx::query_scalar("SELECT kind::text FROM spaces WHERE id = $1")
        .bind(team_space_kind)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(kind, "org");

    // Status and time mapping.
    let (status, published_at, publish_at): (String, Option<DateTime<Utc>>, Option<DateTime<Utc>>) =
        sqlx::query_as(
            "SELECT status, published_at, publish_at FROM records WHERE id = 'vk_buf_personal'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "published");
    assert_eq!(published_at, Some("2026-10-02T00:00:00Z".parse().unwrap()));
    assert_eq!(publish_at, None);

    let (status, published_at, publish_at): (String, Option<DateTime<Utc>>, Option<DateTime<Utc>>) =
        sqlx::query_as(
            "SELECT status, published_at, publish_at FROM records WHERE id = 'vk_buf_commons'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "pending");
    assert_eq!(published_at, None);
    assert_eq!(publish_at, Some("2026-10-20T00:00:00Z".parse().unwrap()));

    let (status, published_at): (String, Option<DateTime<Utc>>) =
        sqlx::query_as("SELECT status, published_at FROM records WHERE id = 'vk_draft'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "published");
    assert_eq!(published_at, Some("2026-10-03T00:00:00Z".parse().unwrap()));

    // Title truncation and original problem.
    let (title, problem_v1): (String, String) = sqlx::query_as(
        "SELECT title, extra->>'problem_v1' FROM records WHERE id = 'vk_title_punct'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(title.chars().count(), 281);
    assert!(title.ends_with('。'));
    assert_eq!(problem_v1.chars().count(), 321);
    let (title, problem_v1): (String, String) = sqlx::query_as(
        "SELECT title, extra->>'problem_v1' FROM records WHERE id = 'vk_title_hard'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(title.chars().count(), 300);
    assert!(title.ends_with('…'));
    assert_eq!(problem_v1.chars().count(), 350);

    // Outcome mapping and original values.
    for (id, expected, original) in [
        ("vk_out_dead", "dead_end", "Cannot reproduce the failure"),
        ("vk_out_work", "workaround", "Partial workaround available"),
        ("vk_out_res", "resolved", "Fixed by upgrading"),
        ("vk_out_info", "info", "General notes"),
    ] {
        let (outcome, outcome_v1): (String, String) =
            sqlx::query_as("SELECT outcome, extra->>'outcome_v1' FROM records WHERE id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(outcome, expected, "{id}");
        assert_eq!(outcome_v1, original, "{id}");
    }
    let sentence: String =
        sqlx::query_scalar("SELECT outcome FROM records WHERE id = 'vk_out_sentence'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(sentence, "resolved");

    // Payload mapping details.
    let (summary, applicable, not_applicable, tags, target_product, target_component): RecordFields =
        sqlx::query_as(
        "SELECT summary, applicable_if, not_applicable_if, tags, target_product, target_component \
         FROM records WHERE id = 'vk_t1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(summary.contains("writable prefix"));
    assert_eq!(applicable, vec!["linux", "global install"]);
    assert_eq!(not_applicable, vec!["sudo allowed"]);
    assert_eq!(tags, vec!["node", "npm"]);
    assert_eq!(target_product.as_deref(), Some("node"));
    assert_eq!(target_component.as_deref(), Some("npm"));
    let (steps, evidence, environment, extra): (
        serde_json::Value,
        serde_json::Value,
        serde_json::Value,
        serde_json::Value,
    ) = sqlx::query_as(
        "SELECT steps, evidence, environment, extra FROM records WHERE id = 'vk_t1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(steps[0]["action"], "set npm prefix");
    assert_eq!(steps[0]["detail"], "avoid writing to system dirs");
    assert_eq!(evidence[0]["kind"], "log");
    assert_eq!(evidence[0]["ref"], "https://example.test/log");
    assert_eq!(environment["os"], "linux");
    assert_eq!(environment["versions"]["node"], "20.1.0");
    assert_eq!(extra["goal"], "install a global package");
    assert_eq!(extra["task_type"], "debug");
    assert_eq!(extra["v1_case_id"], "case-1");
    assert_eq!(extra["v1_report_kind"], "new");
    assert!(extra["observations"].is_array());
    let credential: String =
        sqlx::query_scalar("SELECT credential_id FROM records WHERE id = 'vk_t1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(credential, "key_old", "earliest write audit row wins");

    // Exclusion / inclusion of verify/refute records.
    for excluded in ["vk_v_unref", "vk_r_unref"] {
        assert_eq!(
            count(
                &pool,
                &format!("SELECT count(*) FROM records WHERE id = '{excluded}'")
            )
            .await,
            0,
            "{excluded} should be attestation-only"
        );
    }
    for kept in ["vk_v_ref", "vk_v_other", "vk_v_bad"] {
        assert_eq!(
            count(
                &pool,
                &format!("SELECT count(*) FROM records WHERE id = '{kept}'")
            )
            .await,
            1,
            "{kept} should be migrated"
        );
    }

    // Links.
    assert_eq!(count(&pool, "SELECT count(*) FROM record_links").await, 5);
    let pairs: Vec<(String, String)> =
        sqlx::query_as("SELECT source_id, target_id FROM record_links ORDER BY 1, 2")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        pairs,
        vec![
            ("vk_ref_user".to_owned(), "vk_v_other".to_owned()),
            ("vk_ref_user".to_owned(), "vk_v_ref".to_owned()),
            ("vk_t1".to_owned(), "vk_base".to_owned()),
            ("vk_v_other".to_owned(), "vk_t1".to_owned()),
            ("vk_v_ref".to_owned(), "vk_t1".to_owned()),
        ]
    );
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM record_links WHERE source_id = 'vk_t1' AND target_id = 'vk_v_unref'"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM record_links l WHERE NOT EXISTS \
             (SELECT 1 FROM records r WHERE r.id = l.source_id) OR NOT EXISTS \
             (SELECT 1 FROM records r WHERE r.id = l.target_id)"
        )
        .await,
        0
    );

    // Attestation merge outcomes.
    assert_eq!(count(&pool, "SELECT count(*) FROM attestations").await, 5);
    let (verdict, note): (String, Option<String>) = sqlx::query_as(
        "SELECT verdict, note FROM attestations WHERE record_id = 'vk_t1' AND user_id = 'user:bob'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        verdict, "refute",
        "newer vote overrides older verify verdict"
    );
    assert!(
        note.unwrap().contains("Ubuntu"),
        "note comes from the verify"
    );
    let (verdict, note): (String, Option<String>) = sqlx::query_as(
        "SELECT verdict, note FROM attestations WHERE record_id = 'vk_base' AND user_id = 'user:alice'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(verdict, "refute", "newer verify overrides older vote");
    assert!(note.unwrap().contains("Windows"));
    let vote_only: String = sqlx::query_scalar(
        "SELECT verdict FROM attestations WHERE record_id = 'vk_base' AND user_id = 'user:zhang'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(vote_only, "confirm");
    let self_vote: String = sqlx::query_scalar(
        "SELECT verdict FROM attestations WHERE record_id = 'vk_t1' AND user_id = 'user:alice'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(self_vote, "confirm");
    assert_eq!(
        count(&pool, "SELECT count(*) FROM attestation_events").await,
        8
    );
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM attestations WHERE record_id NOT IN (SELECT id FROM records)"
        )
        .await,
        0
    );

    // API key migration: valid key only, decrypts to the same plaintext.
    assert_eq!(count(&pool, "SELECT count(*) FROM api_keys").await, 1);
    let (id, hash, ciphertext, prefix): (String, String, Vec<u8>, String) =
        sqlx::query_as("SELECT id, secret_hash, secret_ciphertext, prefix FROM api_keys")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(id, "key_valid");
    assert_eq!(hash, sha256_hex(PLAINTEXT_KEY));
    assert_eq!(prefix, "ma3k_valid_p");
    let decrypted = decrypt_secret(&V2_SECRET, &ciphertext).expect("decrypt");
    assert_eq!(decrypted, PLAINTEXT_KEY.as_bytes());
    assert_eq!(sha256_hex(PLAINTEXT_KEY), hash);
    let default_space: Option<String> =
        sqlx::query_scalar("SELECT default_space_id FROM api_keys WHERE id = 'key_valid'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let alice_personal: String = sqlx::query_scalar(
        "SELECT id FROM spaces WHERE kind = 'personal' AND owner_user_id = 'user:alice'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(default_space.as_deref(), Some(alice_personal.as_str()));

    // Vectors.
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM records WHERE embedding IS NOT NULL"
        )
        .await,
        3
    );
    let dims: i32 =
        sqlx::query_scalar("SELECT vector_dims(embedding) FROM records WHERE id = 'vk_t1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(dims, 1024);
    let model: String =
        sqlx::query_scalar("SELECT embedding_model FROM records WHERE id = 'vk_t1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(model, "qwen3.7-text-embedding-flash");
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM records WHERE id = 'vk_t1' AND embedding_hash IS NULL"
        )
        .await,
        1
    );

    // Jobs.
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM jobs WHERE kind = 'embed_record'"
        )
        .await,
        17
    );
    let (dedupe, run_at): (String, DateTime<Utc>) =
        sqlx::query_as("SELECT dedupe_key, run_at FROM jobs WHERE kind = 'publish_pending'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(dedupe, "publish:vk_buf_commons");
    assert_eq!(
        run_at,
        DateTime::parse_from_rfc3339("2026-10-20T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    );
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM jobs WHERE dedupe_key = 'embed:vk_t1'"
        )
        .await,
        1
    );

    // Audit row.
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM admin_audit WHERE action = 'migrate_v1_completed'"
        )
        .await,
        1
    );

    assert_eq!(
        report
            .verify
            .checks
            .iter()
            .map(|check| check.id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "V1", "V2", "V3", "V4", "V5", "V6", "V7", "V8", "V9", "V10", "V11", "V12"
        ]
    );
    let v11 = report
        .verify
        .checks
        .iter()
        .find(|check| check.id == "V11")
        .unwrap();
    assert!(v11.pass, "V11 failed: {v11:#?}");
    assert_eq!(v11.actual["mode"], "lexical");
    assert_eq!(v11.actual["sampled"], 14);
    assert!(
        v11.actual["hit_rate"].as_f64().unwrap() >= 0.9,
        "V11 hit rate: {v11:#?}"
    );
}

#[sqlx::test(migrations = false)]
async fn dry_run_rolls_everything_back(pool: PgPool) {
    let ctx = setup(&pool).await;
    let report = migrate_v1::run(
        &ctx,
        MigrateOptions {
            dry_run: true,
            ..options()
        },
    )
    .await
    .expect("dry run");

    assert!(report.dry_run);
    assert!(report.passed(), "{:#?}", report.verify.checks);
    assert_eq!(count(&pool, "SELECT count(*) FROM users").await, 0);
    assert_eq!(count(&pool, "SELECT count(*) FROM records").await, 0);
    assert_eq!(count(&pool, "SELECT count(*) FROM attestations").await, 0);
    assert_eq!(count(&pool, "SELECT count(*) FROM jobs").await, 0);
    assert_eq!(count(&pool, "SELECT count(*) FROM admin_audit").await, 0);
    assert_eq!(count(&pool, "SELECT count(*) FROM spaces").await, 1);
}

#[sqlx::test(migrations = false)]
async fn rebuild_is_idempotent(pool: PgPool) {
    let ctx = setup(&pool).await;
    let first = migrate_v1::run(&ctx, options()).await.expect("first run");
    assert!(first.passed());
    let second = migrate_v1::run(&ctx, options()).await.expect("second run");
    assert!(second.passed());
    assert_eq!(
        serde_json::to_value(&first.counts).unwrap(),
        serde_json::to_value(&second.counts).unwrap()
    );
    assert_eq!(count(&pool, "SELECT count(*) FROM records").await, 17);
    assert_eq!(count(&pool, "SELECT count(*) FROM users").await, 5);
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM admin_audit WHERE action = 'migrate_v1_completed'"
        )
        .await,
        2
    );
}

#[sqlx::test(migrations = false)]
async fn cutover_guard_requires_force(pool: PgPool) {
    let ctx = setup(&pool).await;
    sqlx::query(
        "INSERT INTO admin_audit (actor_id, action, target) \
         VALUES ('system', 'cutover_completed', 'ma3v2')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let error = migrate_v1::run(&ctx, options()).await.expect_err("guard");
    assert!(error.to_string().contains("cut over"), "{error}");

    let report = migrate_v1::run(
        &ctx,
        MigrateOptions {
            force_rebuild: true,
            ..options()
        },
    )
    .await
    .expect("forced rebuild");
    assert!(report.passed());
}

#[sqlx::test(migrations = false)]
async fn verify_only_reports_all_checks(pool: PgPool) {
    let ctx = setup(&pool).await;
    migrate_v1::run(&ctx, options()).await.expect("migration");
    let report = migrate_v1::verify(&ctx, &options()).await.expect("verify");
    assert!(report.passed(), "{:#?}", report.checks);
    assert_eq!(report.checks.len(), 12);
    assert!(report.counts["votes_kept"].as_u64().unwrap() == 4);
}

#[sqlx::test(migrations = false)]
async fn skips_api_keys_when_v1_secret_is_missing(pool: PgPool) {
    let ctx = setup(&pool).await;
    let report = migrate_v1::run(
        &ctx,
        MigrateOptions {
            v1_key_secret: Some(String::new()),
            v1_key_secret_env: "MA3_V1_SECRET_THAT_IS_NOT_SET".to_owned(),
            ..MigrateOptions::default()
        },
    )
    .await
    .expect("migration without v1 secret");

    assert_eq!(report.api_keys.migrated, 0);
    assert_eq!(report.api_keys.skipped.len(), 1);
    assert_eq!(count(&pool, "SELECT count(*) FROM api_keys").await, 0);
}
