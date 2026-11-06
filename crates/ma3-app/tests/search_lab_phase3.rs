mod common;

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use common::*;
use ma3_app::admin::{self, CaseInput, SearchLabParams};
use ma3_app::context::AppConfig;
use ma3_app::error::AppError;
use ma3_app::knowledge::{RetrievalConfig, Scope};
use ma3_app::ports::{Embedder, PortResult};
use ma3_core::ranking;
use sqlx::PgPool;

fn with_admins(mut env: Env, user_id: &str) -> Env {
    env.ctx = env.ctx.clone().with_config(AppConfig {
        admin_user_ids: HashSet::from([user_id.to_owned()]),
        ..AppConfig::for_tests()
    });
    env
}

fn admin_actor(user_id: &str) -> ma3_app::actor::RequestActor {
    let mut actor = actor(user_id);
    actor.actor.is_platform_admin = true;
    actor
}

/// Returns a different vector on every call and counts query embeddings only.
struct CountingEmbedder {
    query_calls: Arc<AtomicUsize>,
}

impl CountingEmbedder {
    fn vector(&self, call: usize) -> Vec<f32> {
        let mut vector = vec![0.0f32; 1024];
        vector[0] = 1.0;
        vector[(call % 1023) + 1] = (call as f32) + 1.0;
        vector
    }
}

#[async_trait]
impl Embedder for CountingEmbedder {
    fn model(&self) -> &str {
        "counting-embedding"
    }

    fn dimensions(&self) -> usize {
        1024
    }

    async fn embed_query(&self, _query: &str) -> PortResult<Vec<f32>> {
        let call = self.query_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.vector(call))
    }

    async fn embed_documents(&self, documents: &[String]) -> PortResult<Vec<Vec<f32>>> {
        Ok(documents.iter().map(|_| self.vector(0)).collect())
    }
}

/// Fails every query embedding while still counting attempts.
struct FailingQueryEmbedder {
    query_calls: Arc<AtomicUsize>,
    timeout: bool,
}

#[async_trait]
impl Embedder for FailingQueryEmbedder {
    fn model(&self) -> &str {
        "failing-query-embedding"
    }

    fn dimensions(&self) -> usize {
        1024
    }

    async fn embed_query(&self, _query: &str) -> PortResult<Vec<f32>> {
        self.query_calls.fetch_add(1, Ordering::SeqCst);
        if self.timeout {
            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        }
        Err(anyhow::anyhow!("embedding provider unavailable"))
    }

    async fn embed_documents(&self, _documents: &[String]) -> PortResult<Vec<Vec<f32>>> {
        Err(anyhow::anyhow!("embedding provider unavailable"))
    }
}

fn case_input(query: &str, expectation: &str) -> CaseInput {
    CaseInput {
        query: query.to_owned(),
        scope: Scope::Commons,
        tags: Vec::new(),
        target_product: None,
        limit: 20,
        intent: "find_record".to_owned(),
        category: "missed_recall".to_owned(),
        expectation: expectation.to_owned(),
        critical: false,
        note: String::new(),
    }
}

#[test]
fn retrieval_defaults_match_the_production_pipeline_and_bounds_are_strict() {
    let config = RetrievalConfig::default();
    assert!(config.vector_enabled && config.trigram_enabled && config.identifier_enabled);
    assert_eq!(config.vector_floor, ranking::VECTOR_FLOOR);
    assert_eq!(config.vector_relative, ranking::VECTOR_RELATIVE);
    assert_eq!(config.trigram_floor, ranking::TRIGRAM_FLOOR);
    assert_eq!(config.trigram_relative, ranking::TRIGRAM_RELATIVE);
    assert!(config.validate().is_ok());

    for broken in [
        RetrievalConfig {
            vector_floor: f64::NAN,
            ..config
        },
        RetrievalConfig {
            trigram_relative: f64::INFINITY,
            ..config
        },
        RetrievalConfig {
            trigram_floor: 1.1,
            ..config
        },
        RetrievalConfig {
            vector_enabled: false,
            trigram_enabled: false,
            identifier_enabled: false,
            ..config
        },
    ] {
        assert!(broken.validate().is_err(), "{broken:?}");
    }

    // A fixed-floor-dominant experiment and an absolute-only threshold are
    // both valid; neither invalidates an otherwise usable configuration.
    assert!(
        RetrievalConfig {
            vector_floor: 0.9,
            vector_relative: 0.8,
            trigram_floor: 0.4,
            trigram_relative: 0.0,
            ..config
        }
        .validate()
        .is_ok()
    );
}

#[sqlx::test(migrations = false)]
async fn candidate_settings_are_per_run_and_never_mutate_global_defaults(pool: PgPool) {
    let env = Env::new(pool).await;
    let author = env.user("user:p3-config-author", "p3-config-author").await;
    let title = "Phase3ConfigToken record";
    let record_id = publish_commons(
        &env,
        &author,
        title,
        &long_summary("Phase3ConfigToken conclusion"),
    )
    .await;
    sqlx::query(
        "INSERT INTO search_lab_cases (id, query, expectation, created_by) \
         VALUES ('case_p3_config', $1, 'match', $2)",
    )
    .bind(title)
    .bind(author.user_id())
    .execute(env.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO search_judgments (id, case_id, query, record_id, relevance, created_by) \
         VALUES ('judg_p3_config', 'case_p3_config', $1, $2, 3, $3)",
    )
    .bind(title)
    .bind(&record_id)
    .bind(author.user_id())
    .execute(env.pool())
    .await
    .unwrap();

    let default_run = ma3_app::eval::run_experiment(&env.ctx, RetrievalConfig::default())
        .await
        .unwrap();
    assert!(default_run.complete);
    assert!(default_run.stable);
    assert!(default_run.report.hit_rate.unwrap_or(0.0) > 0.0);

    let candidate = RetrievalConfig {
        trigram_enabled: false,
        ..RetrievalConfig::default()
    };
    let candidate_run = ma3_app::eval::run_experiment(&env.ctx, candidate)
        .await
        .unwrap();
    assert!(!candidate_run.retrieval.trigram_enabled);

    let default_again = ma3_app::eval::run_experiment(&env.ctx, RetrievalConfig::default())
        .await
        .unwrap();
    assert_eq!(default_again.retrieval, RetrievalConfig::default());
    assert_eq!(
        default_again.dataset_fingerprint,
        default_run.dataset_fingerprint
    );

    let invalid = ma3_app::eval::run_experiment(
        &env.ctx,
        RetrievalConfig {
            vector_floor: f64::NAN,
            ..RetrievalConfig::default()
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(invalid, AppError::Validation(_)));
}

#[sqlx::test(migrations = false)]
async fn fingerprints_detect_dataset_vector_attestation_and_link_changes(pool: PgPool) {
    let env = Env::new(pool).await;
    let author = env.user("user:p3-fp-author", "p3-fp-author").await;
    let attester = env.user("user:p3-fp-attester", "p3-fp-attester").await;
    let title = "Phase3FingerprintToken record";
    let record_id = publish_commons(
        &env,
        &author,
        title,
        &long_summary("Phase3FingerprintToken conclusion"),
    )
    .await;
    sqlx::query(
        "INSERT INTO search_lab_cases (id, query, expectation, created_by) \
         VALUES ('case_p3_fp', $1, 'match', $2)",
    )
    .bind(title)
    .bind(author.user_id())
    .execute(env.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO search_judgments (id, case_id, query, record_id, relevance, created_by) \
         VALUES ('judg_p3_fp', 'case_p3_fp', $1, $2, 3, $3)",
    )
    .bind(title)
    .bind(&record_id)
    .bind(author.user_id())
    .execute(env.pool())
    .await
    .unwrap();

    let corpus_before = ma3_store::repo::search_lab_reports::corpus_fingerprint(env.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE records SET embedding_hash = 'vector-update' WHERE id = $1")
        .bind(&record_id)
        .execute(env.pool())
        .await
        .unwrap();
    let corpus_vector = ma3_store::repo::search_lab_reports::corpus_fingerprint(env.pool())
        .await
        .unwrap();
    assert_ne!(corpus_before, corpus_vector);

    sqlx::query(
        "INSERT INTO attestations (record_id, user_id, verdict) VALUES ($1, $2, 'confirm')",
    )
    .bind(&record_id)
    .bind(attester.user_id())
    .execute(env.pool())
    .await
    .unwrap();
    let corpus_attestation = ma3_store::repo::search_lab_reports::corpus_fingerprint(env.pool())
        .await
        .unwrap();
    assert_ne!(corpus_vector, corpus_attestation);

    let updated_at: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT updated_at FROM records WHERE id = $1")
            .bind(&record_id)
            .fetch_one(env.pool())
            .await
            .unwrap();
    let vector = format!("[1{}]", ",0".repeat(1023));
    sqlx::query("UPDATE records SET embedding = $1::vector, updated_at = $2 WHERE id = $3")
        .bind(&vector)
        .bind(updated_at)
        .bind(&record_id)
        .execute(env.pool())
        .await
        .unwrap();
    let corpus_embedding = ma3_store::repo::search_lab_reports::corpus_fingerprint(env.pool())
        .await
        .unwrap();
    assert_ne!(
        corpus_attestation, corpus_embedding,
        "a vector-only change with unchanged timestamps/hashes must change the fingerprint"
    );

    let dataset_before = admin::current_dataset_fingerprint(&env.ctx).await.unwrap();
    sqlx::query("UPDATE search_judgments SET relevance = 2 WHERE id = 'judg_p3_fp'")
        .execute(env.pool())
        .await
        .unwrap();
    let dataset_after = admin::current_dataset_fingerprint(&env.ctx).await.unwrap();
    assert_ne!(dataset_before, dataset_after);
}

#[sqlx::test(migrations = false)]
async fn reports_are_immutable_and_private_comparisons_leave_no_trace(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:p3-admin");
    let _admin_user = env.user("user:p3-admin", "p3-admin").await;
    let admin = admin_actor("user:p3-admin");
    let author = env.user("user:p3-report-author", "p3-report-author").await;
    let title = "Phase3ReportToken record";
    let record_id = publish_commons(
        &env,
        &author,
        title,
        &long_summary("Phase3ReportToken conclusion"),
    )
    .await;
    let case = admin::save_case(&env.ctx, &admin, case_input(title, "match"))
        .await
        .unwrap();
    admin::save_label(
        &env.ctx,
        &admin,
        Scope::Commons,
        &case.id,
        &record_id,
        3,
        "direct",
    )
    .await
    .unwrap();

    let (baseline_id, candidate_id) =
        admin::run_commons_experiment(&env.ctx, &admin, RetrievalConfig::default())
            .await
            .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM search_lab_reports")
        .fetch_one(env.pool())
        .await
        .unwrap();
    assert_eq!(count, 2);
    let candidate = admin::stored_report(&env.ctx, &admin, &candidate_id)
        .await
        .unwrap();
    let baseline = admin::stored_report(&env.ctx, &admin, &baseline_id)
        .await
        .unwrap();
    let comparison = ma3_app::eval::compare_runs(
        &candidate.run,
        &baseline.run,
        ma3_app::eval::EvalOptions { max_drop: 0.02 },
    );
    assert!(comparison.valid, "{:?}", comparison.invalid_reasons);

    let update = sqlx::query("UPDATE search_lab_reports SET role = 'run' WHERE id = $1")
        .bind(&candidate_id)
        .execute(env.pool())
        .await;
    assert!(update.is_err(), "reports must be append-only");
    let delete = sqlx::query("DELETE FROM search_lab_reports WHERE id = $1")
        .bind(&candidate_id)
        .execute(env.pool())
        .await;
    assert!(delete.is_err(), "reports must be append-only");

    let private_id = write_private(
        &env,
        &admin,
        "Phase3PrivateToken record",
        &long_summary("Phase3PrivateToken conclusion"),
    )
    .await;
    let before_reports: i64 = sqlx::query_scalar("SELECT count(*) FROM search_lab_reports")
        .fetch_one(env.pool())
        .await
        .unwrap();
    let before_logs: i64 = sqlx::query_scalar("SELECT count(*) FROM search_logs")
        .fetch_one(env.pool())
        .await
        .unwrap();
    let comparison = admin::compare_query(
        &env.ctx,
        &admin,
        SearchLabParams {
            query: "Phase3PrivateToken".to_owned(),
            scope: Scope::Private,
            space: None,
            tags: Vec::new(),
            target_product: None,
            limit: 10,
        },
        RetrievalConfig {
            trigram_enabled: false,
            ..RetrievalConfig::default()
        },
    )
    .await
    .unwrap();
    assert!(!comparison.channels.is_empty());
    assert!(
        comparison
            .candidate
            .hits
            .iter()
            .any(|hit| hit.id == private_id)
    );
    let after_reports: i64 = sqlx::query_scalar("SELECT count(*) FROM search_lab_reports")
        .fetch_one(env.pool())
        .await
        .unwrap();
    let after_logs: i64 = sqlx::query_scalar("SELECT count(*) FROM search_logs")
        .fetch_one(env.pool())
        .await
        .unwrap();
    assert_eq!(before_reports, after_reports);
    assert_eq!(before_logs, after_logs);
}

#[sqlx::test(migrations = false)]
async fn issue_verification_requires_a_matching_fresh_report(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:p3-issue-admin");
    let _admin_user = env.user("user:p3-issue-admin", "p3-issue-admin").await;
    let admin = admin_actor("user:p3-issue-admin");
    let author = env.user("user:p3-issue-author", "p3-issue-author").await;
    let title = "Phase3IssueToken record";
    let record_id = publish_commons(
        &env,
        &author,
        title,
        &long_summary("Phase3IssueToken conclusion"),
    )
    .await;
    let case = admin::save_case(&env.ctx, &admin, case_input(title, "match"))
        .await
        .unwrap();
    admin::save_label(
        &env.ctx,
        &admin,
        Scope::Commons,
        &case.id,
        &record_id,
        3,
        "direct",
    )
    .await
    .unwrap();
    let (_, report_id) =
        admin::run_commons_experiment(&env.ctx, &admin, RetrievalConfig::default())
            .await
            .unwrap();

    let resolved = admin::IssueInput {
        category: "ranking".to_owned(),
        status: "resolved".to_owned(),
        title: "Ranking fixed".to_owned(),
        diagnosis: "fused order corrected".to_owned(),
        case_ids: vec![case.id.clone()],
        change_reference: "commit abc".to_owned(),
        verification_report_id: Some(report_id.clone()),
        replacement_record_id: None,
        verification_evidence: "report passes".to_owned(),
        feedback_id: None,
        source: "manual".to_owned(),
    };
    let issue = admin::create_issue(&env.ctx, &admin, resolved.clone())
        .await
        .unwrap();
    assert_eq!(issue.row.status, "resolved");

    let missing = admin::create_issue(
        &env.ctx,
        &admin,
        admin::IssueInput {
            verification_report_id: Some("labrep_missing".to_owned()),
            ..resolved.clone()
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(
        missing,
        AppError::NotFound | AppError::Validation(_)
    ));

    // A report cannot close a case added after the run.
    let extra = admin::save_case(
        &env.ctx,
        &admin,
        CaseInput {
            query: "Phase3IssueExtraToken".to_owned(),
            ..case_input("Phase3IssueExtraToken", "no_match")
        },
    )
    .await
    .unwrap();
    let wrong = admin::create_issue(
        &env.ctx,
        &admin,
        admin::IssueInput {
            case_ids: vec![extra.id.clone()],
            ..resolved.clone()
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(wrong, AppError::Validation(_)));

    // Changing the corpus/ranking inputs makes the old report stale even when
    // labels and case definitions are unchanged.
    sqlx::query("UPDATE records SET embedding_hash = 'corpus-changed' WHERE id = $1")
        .bind(&record_id)
        .execute(env.pool())
        .await
        .unwrap();
    let corpus_stale = admin::create_issue(&env.ctx, &admin, resolved.clone())
        .await
        .unwrap_err();
    assert!(matches!(corpus_stale, AppError::Validation(_)));

    // Changing the dataset makes the old report stale.
    sqlx::query("UPDATE search_judgments SET relevance = 2 WHERE case_id = $1")
        .bind(&case.id)
        .execute(env.pool())
        .await
        .unwrap();
    let stale = admin::create_issue(&env.ctx, &admin, resolved.clone())
        .await
        .unwrap_err();
    assert!(matches!(stale, AppError::Validation(_)));

    // A resolved issue cannot change category without re-verification.
    let changed = admin::IssueInput {
        category: "knowledge_gap".to_owned(),
        status: "resolved".to_owned(),
        ..resolved
    };
    let error = admin::update_issue(&env.ctx, &admin, &issue.row.id, changed)
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::Validation(_)));
}

#[sqlx::test(migrations = false)]
async fn knowledge_gap_and_scope_verification_need_real_evidence(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:p3-gap-admin");
    let _admin_user = env.user("user:p3-gap-admin", "p3-gap-admin").await;
    let admin = admin_actor("user:p3-gap-admin");
    let author = env.user("user:p3-gap-author", "p3-gap-author").await;
    let replacement = publish_commons(
        &env,
        &author,
        "Phase3GapToken replacement",
        &long_summary("Phase3GapToken replacement conclusion"),
    )
    .await;
    let private = write_private(
        &env,
        &admin,
        "Phase3GapPrivate",
        &long_summary("Phase3GapPrivate conclusion"),
    )
    .await;

    let gap = admin::IssueInput {
        category: "knowledge_gap".to_owned(),
        status: "resolved".to_owned(),
        title: "Add missing record".to_owned(),
        diagnosis: "no record existed".to_owned(),
        case_ids: Vec::new(),
        change_reference: "record published".to_owned(),
        verification_report_id: None,
        replacement_record_id: Some(replacement.clone()),
        verification_evidence: "published and linked".to_owned(),
        feedback_id: None,
        source: "knowledge_gap".to_owned(),
    };
    let created = admin::create_issue(&env.ctx, &admin, gap.clone())
        .await
        .unwrap();
    assert_eq!(created.row.category, "knowledge_gap");

    let private_gap = admin::create_issue(
        &env.ctx,
        &admin,
        admin::IssueInput {
            replacement_record_id: Some(private),
            ..gap.clone()
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(private_gap, AppError::Validation(_)));

    let scope = admin::IssueInput {
        category: "scope".to_owned(),
        status: "resolved".to_owned(),
        title: "Scope clarified".to_owned(),
        diagnosis: "personal record is not in Commons".to_owned(),
        case_ids: Vec::new(),
        change_reference: String::new(),
        verification_report_id: None,
        replacement_record_id: None,
        verification_evidence: String::new(),
        feedback_id: None,
        source: "manual".to_owned(),
    };
    let empty_evidence = admin::create_issue(&env.ctx, &admin, scope.clone())
        .await
        .unwrap_err();
    assert!(matches!(empty_evidence, AppError::Validation(_)));
    let verified = admin::create_issue(
        &env.ctx,
        &admin,
        admin::IssueInput {
            verification_evidence: "checked both scopes".to_owned(),
            ..scope
        },
    )
    .await
    .unwrap();
    assert_eq!(verified.row.status, "resolved");
}

#[sqlx::test(migrations = false)]
async fn false_recall_closure_rejects_a_hit_with_known_irrelevant_top5(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:p3-precision-admin");
    let _admin_user = env
        .user("user:p3-precision-admin", "p3-precision-admin")
        .await;
    let admin = admin_actor("user:p3-precision-admin");
    let author = env
        .user("user:p3-precision-author", "p3-precision-author")
        .await;
    let answer = publish_commons(
        &env,
        &author,
        "Phase3PrecisionToken answer",
        &long_summary("Phase3PrecisionToken correct conclusion"),
    )
    .await;
    let noise = publish_commons(
        &env,
        &author,
        "Phase3PrecisionToken noise",
        &long_summary("Phase3PrecisionToken unrelated conclusion"),
    )
    .await;
    let case = admin::save_case(
        &env.ctx,
        &admin,
        case_input("Phase3PrecisionToken", "match"),
    )
    .await
    .unwrap();
    admin::save_label(
        &env.ctx,
        &admin,
        Scope::Commons,
        &case.id,
        &answer,
        3,
        "direct",
    )
    .await
    .unwrap();
    admin::save_label(
        &env.ctx,
        &admin,
        Scope::Commons,
        &case.id,
        &noise,
        0,
        "irrelevant",
    )
    .await
    .unwrap();
    let report = ma3_app::eval::run_experiment(&env.ctx, RetrievalConfig::default())
        .await
        .unwrap();
    let score = report
        .report
        .queries
        .iter()
        .find(|score| score.case_id == case.id)
        .unwrap();
    assert_eq!(score.hit, Some(true));
    assert!(score.results.iter().any(|row| row.relevance == Some(0)));

    let (_, report_id) =
        admin::run_commons_experiment(&env.ctx, &admin, RetrievalConfig::default())
            .await
            .unwrap();
    let error = admin::create_issue(
        &env.ctx,
        &admin,
        admin::IssueInput {
            category: "false_recall".to_owned(),
            status: "resolved".to_owned(),
            title: "False recall".to_owned(),
            diagnosis: "noise still appears".to_owned(),
            case_ids: vec![case.id],
            change_reference: "filter".to_owned(),
            verification_report_id: Some(report_id),
            replacement_record_id: None,
            verification_evidence: "checked".to_owned(),
            feedback_id: None,
            source: "manual".to_owned(),
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AppError::Validation(_)), "{error:?}");
}

#[sqlx::test(migrations = false)]
async fn compare_query_embeds_once_and_reuses_the_baseline_vector(pool: PgPool) {
    let mut env = with_admins(Env::new(pool).await, "user:p3-embed-admin");
    let _admin_user = env.user("user:p3-embed-admin", "p3-embed-admin").await;
    let admin = admin_actor("user:p3-embed-admin");
    let author = env.user("user:p3-embed-author", "p3-embed-author").await;
    let calls = Arc::new(AtomicUsize::new(0));
    env.ctx = env.ctx.clone().with_embedder(Arc::new(CountingEmbedder {
        query_calls: calls.clone(),
    }));
    let title = "Phase3EmbeddingToken record";
    publish_commons(
        &env,
        &author,
        title,
        &long_summary("Phase3EmbeddingToken conclusion"),
    )
    .await;

    let comparison = admin::compare_query(
        &env.ctx,
        &admin,
        SearchLabParams {
            query: title.to_owned(),
            scope: Scope::Commons,
            space: None,
            tags: Vec::new(),
            target_product: None,
            limit: 10,
        },
        RetrievalConfig {
            trigram_enabled: false,
            ..RetrievalConfig::default()
        },
    )
    .await
    .unwrap();

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "baseline and candidate must share one provider call"
    );
    let baseline_vector = comparison
        .baseline
        .query_vector
        .as_ref()
        .expect("baseline embedding");
    let candidate_vector = comparison
        .candidate
        .query_vector
        .as_ref()
        .expect("candidate embedding");
    assert_eq!(
        candidate_vector, baseline_vector,
        "candidate must use the baseline vector even though the provider is non-deterministic"
    );
}

#[sqlx::test(migrations = false)]
async fn pair_experiment_embeds_once_per_case(pool: PgPool) {
    let mut env = Env::new(pool).await;
    let author = env.user("user:p3-pair-author", "p3-pair-author").await;
    let title = "Phase3PairToken record";
    let record_id = publish_commons(
        &env,
        &author,
        title,
        &long_summary("Phase3PairToken conclusion"),
    )
    .await;
    sqlx::query(
        "INSERT INTO search_lab_cases (id, query, expectation, created_by) \
         VALUES ('case_p3_pair', $1, 'match', $2)",
    )
    .bind(title)
    .bind(author.user_id())
    .execute(env.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO search_judgments (id, case_id, query, record_id, relevance, created_by) \
         VALUES ('judg_p3_pair', 'case_p3_pair', $1, $2, 3, $3)",
    )
    .bind(title)
    .bind(&record_id)
    .bind(author.user_id())
    .execute(env.pool())
    .await
    .unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    env.ctx = env.ctx.clone().with_embedder(Arc::new(CountingEmbedder {
        query_calls: calls.clone(),
    }));
    let (baseline, candidate) = ma3_app::eval::run_pair_experiment(
        &env.ctx,
        RetrievalConfig {
            trigram_enabled: false,
            ..RetrievalConfig::default()
        },
    )
    .await
    .unwrap();

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the candidate run must reuse the single baseline embedding for the case"
    );
    assert_eq!(baseline.report.queries.len(), 1);
    assert_eq!(candidate.report.queries.len(), 1);
}

#[sqlx::test(migrations = false)]
async fn degraded_baseline_embedding_is_not_retried_for_the_candidate(pool: PgPool) {
    let mut env = with_admins(Env::new(pool).await, "user:p3-degraded-admin");
    let _admin_user = env
        .user("user:p3-degraded-admin", "p3-degraded-admin")
        .await;
    let admin = admin_actor("user:p3-degraded-admin");
    let author = env
        .user("user:p3-degraded-author", "p3-degraded-author")
        .await;
    let title = "Phase3DegradedToken record";
    let record_id = publish_commons(
        &env,
        &author,
        title,
        &long_summary("Phase3DegradedToken conclusion"),
    )
    .await;

    let calls = Arc::new(AtomicUsize::new(0));
    env.ctx = env
        .ctx
        .clone()
        .with_embedder(Arc::new(FailingQueryEmbedder {
            query_calls: calls.clone(),
            timeout: false,
        }));
    let comparison = admin::compare_query(
        &env.ctx,
        &admin,
        SearchLabParams {
            query: title.to_owned(),
            scope: Scope::Commons,
            space: None,
            tags: Vec::new(),
            target_product: None,
            limit: 10,
        },
        RetrievalConfig::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "a failed baseline embedding must not be retried for the candidate"
    );
    assert!(comparison.baseline.query_vector.is_none());
    assert!(
        comparison.candidate.query_vector.is_none(),
        "the candidate must stay degraded instead of silently re-embedding"
    );

    sqlx::query(
        "INSERT INTO search_lab_cases (id, query, expectation, created_by) \
         VALUES ('case_p3_degraded', $1, 'match', $2)",
    )
    .bind(title)
    .bind(author.user_id())
    .execute(env.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO search_judgments (id, case_id, query, record_id, relevance, created_by) \
         VALUES ('judg_p3_degraded', 'case_p3_degraded', $1, $2, 3, $3)",
    )
    .bind(title)
    .bind(&record_id)
    .bind(author.user_id())
    .execute(env.pool())
    .await
    .unwrap();

    calls.store(0, Ordering::SeqCst);
    let rejected = ma3_app::eval::run_pair_experiment(&env.ctx, RetrievalConfig::default()).await;
    assert!(
        rejected.is_err(),
        "a degraded baseline must reject the whole-set comparison"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "the whole-set candidate must not retry a failed baseline embedding"
    );
    calls.store(0, Ordering::SeqCst);
    env.ctx = env
        .ctx
        .clone()
        .with_embedder(Arc::new(FailingQueryEmbedder {
            query_calls: calls.clone(),
            timeout: true,
        }));
    let comparison = admin::compare_query(
        &env.ctx,
        &admin,
        SearchLabParams {
            query: title.to_owned(),
            scope: Scope::Commons,
            space: None,
            tags: Vec::new(),
            target_product: None,
            limit: 10,
        },
        RetrievalConfig::default(),
    )
    .await
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    for run in [&comparison.baseline, &comparison.candidate] {
        let vector = run
            .trace
            .as_ref()
            .unwrap()
            .channels
            .iter()
            .find(|row| row.channel == ma3_app::knowledge::TraceChannel::Vector)
            .unwrap();
        assert_eq!(vector.state, ma3_app::knowledge::ChannelState::Timeout);
    }
}
