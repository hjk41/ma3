mod common;

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use common::*;
use ma3_app::adapters::FakeEmbedder;
use ma3_app::admin::{self, ExpectedOutcome, SearchLabParams};
use ma3_app::context::AppConfig;
use ma3_app::error::AppError;
use ma3_app::knowledge::{self, AttestParams, AttestVerdict, Scope};
use ma3_app::ports::{Embedder, PortResult};
use ma3_core::model::{FlagReason, LinkKind, LinkSpec, RecordId, RecordStatus};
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

struct FailingEmbedder;

#[async_trait]
impl Embedder for FailingEmbedder {
    fn model(&self) -> &str {
        "failing-embedding"
    }

    fn dimensions(&self) -> usize {
        8
    }

    async fn embed_query(&self, _query: &str) -> PortResult<Vec<f32>> {
        Err(anyhow::anyhow!("embedding provider unavailable"))
    }

    async fn embed_documents(&self, _documents: &[String]) -> PortResult<Vec<Vec<f32>>> {
        Err(anyhow::anyhow!("embedding provider unavailable"))
    }
}

#[sqlx::test(migrations = false)]
async fn dashboard_counts_seeded_activity(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:author", "author").await;
    let id = publish_commons(
        &env,
        &author,
        "Dashboard seeded record",
        &long_summary("Dashboard seeded conclusion"),
    )
    .await;
    ma3_store::repo::search_logs::insert(
        env.pool(),
        author.user_id(),
        Some("session:test"),
        "dashboard seeded query",
        "commons",
        std::slice::from_ref(&id),
        5,
        env.clock.now(),
    )
    .await
    .unwrap();

    let dashboard = admin::dashboard(&env.ctx, &admin).await.unwrap();
    assert_eq!(dashboard.users_total, 2);
    assert_eq!(dashboard.users_new_7d, 2);
    assert_eq!(dashboard.users_active_search_7d, 1);
    assert_eq!(dashboard.users_active_write_7d, 1);
    assert_eq!(dashboard.daily.len(), 14);
    assert!(
        dashboard
            .records
            .iter()
            .any(|row| row.kind == "commons" && row.status == "published" && row.count >= 1)
    );
    assert_eq!(
        dashboard
            .orgs_by_state
            .iter()
            .map(|row| row.count)
            .sum::<i64>(),
        0
    );

    let denied = admin::dashboard(&env.ctx, &author).await.unwrap_err();
    assert!(matches!(denied, AppError::NotFound));
}

#[sqlx::test(migrations = false)]
async fn commons_flags_hide_and_restore_with_reason(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:flag-author", "flag-author").await;
    let reporter = env.user("user:flag-reporter", "flag-reporter").await;
    let id = publish_commons(
        &env,
        &author,
        "Flagged Commons record",
        &long_summary("Flagged Commons conclusion"),
    )
    .await;
    knowledge::attest(
        &env.ctx,
        &reporter,
        AttestParams {
            record_id: id.clone(),
            verdict: AttestVerdict::Flag,
            note: Some("contains private data".to_owned()),
            reason: Some(FlagReason::Privacy),
            environment: serde_json::Map::new(),
            evidence: Vec::new(),
            search_id: None,
        },
    )
    .await
    .unwrap();

    let private_id = write_private(
        &env,
        &author,
        "Private flagged record",
        &long_summary("Private flagged conclusion"),
    )
    .await;
    sqlx::query(
        "INSERT INTO flags (id, record_id, reporter_id, reason, note, status) \
         VALUES ('flag_private', $1, $2, 'spam', 'private note', 'open')",
    )
    .bind(&private_id)
    .bind(reporter.user_id())
    .execute(env.pool())
    .await
    .unwrap();

    let flags = admin::list_flags(&env.ctx, &admin).await.unwrap();
    assert_eq!(flags.len(), 1, "private-space flags must not be listed");
    let flag = &flags[0];
    assert_eq!(flag.record_id, id);

    admin::resolve_flag(
        &env.ctx,
        &admin,
        &flag.id,
        admin::AdminFlagAction::Hide,
        Some("leaked credentials"),
    )
    .await
    .unwrap();
    assert!(!knowledge::anonymous_visible(&env.ctx, &id).await.unwrap());
    let view = knowledge::get(&env.ctx, &author, &id).await.unwrap();
    assert_eq!(view.status, RecordStatus::Hidden);
    assert_eq!(view.hidden_reason.as_deref(), Some("leaked credentials"));

    admin::resolve_flag(
        &env.ctx,
        &admin,
        &flag.id,
        admin::AdminFlagAction::Restore,
        None,
    )
    .await
    .unwrap();
    let view = knowledge::get(&env.ctx, &author, &id).await.unwrap();
    assert_eq!(view.status, RecordStatus::Published);
    assert!(knowledge::anonymous_visible(&env.ctx, &id).await.unwrap());

    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM admin_audit WHERE action IN ('flag.hide','flag.restore')",
    )
    .fetch_one(env.pool())
    .await
    .unwrap();
    assert_eq!(audits, 2);
}

#[sqlx::test(migrations = false)]
async fn ban_blocks_writes_and_searches_with_a_clear_error(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:banned", "banned-user").await;
    admin::ban_user(&env.ctx, &admin, author.user_id(), "abuse")
        .await
        .unwrap();

    let mut banned = author.clone();
    banned.actor.banned = true;
    let write = knowledge::write(
        &env.ctx,
        &banned,
        write_params("Banned write", &long_summary("Banned write conclusion")),
    )
    .await
    .unwrap_err();
    assert!(matches!(write, AppError::AccountSuspended));
    assert_eq!(write.code(), "forbidden");
    let search = knowledge::search(
        &env.ctx,
        &banned,
        ma3_app::knowledge::SearchParams {
            query: "anything".to_owned(),
            scope: ma3_app::knowledge::Scope::All,
            space: None,
            tags: Vec::new(),
            target_product: None,
            limit: 5,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(search, AppError::AccountSuspended));

    admin::unban_user(&env.ctx, &admin, author.user_id())
        .await
        .unwrap();
    write_private(
        &env,
        &author,
        "Unbanned write",
        &long_summary("Unbanned write conclusion"),
    )
    .await;
}

fn private_params(query: &str, limit: u32) -> SearchLabParams {
    SearchLabParams {
        query: query.to_owned(),
        scope: Scope::Private,
        space: None,
        tags: Vec::new(),
        target_product: None,
        limit,
    }
}

fn all_params(query: &str, limit: u32) -> SearchLabParams {
    SearchLabParams {
        query: query.to_owned(),
        scope: Scope::All,
        space: None,
        tags: Vec::new(),
        target_product: None,
        limit,
    }
}

#[sqlx::test(migrations = false)]
async fn search_lab_scopes_follow_actor_access_without_side_effects(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:lab-author", "lab-author").await;
    let private_id = write_private(
        &env,
        &admin,
        "ESP32 power cut private",
        &long_summary("ESP32 private conclusion"),
    )
    .await;
    let commons_id = publish_commons(
        &env,
        &author,
        "ESP32 power cut commons",
        &long_summary("ESP32 commons conclusion"),
    )
    .await;

    sqlx::query("DELETE FROM usage_events")
        .execute(env.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM search_logs")
        .execute(env.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM rate_counters")
        .execute(env.pool())
        .await
        .unwrap();

    let commons = admin::run_search(
        &env.ctx,
        &admin,
        SearchLabParams::commons("ESP32 power cut", 10),
    )
    .await
    .unwrap();
    assert!(commons.hits.iter().any(|hit| hit.id == commons_id));
    assert!(commons.hits.iter().all(|hit| hit.id != private_id));
    let trace = commons.trace.as_ref().expect("lab search returns a trace");
    assert!(
        trace.channels.iter().all(|channel| channel
            .candidates
            .iter()
            .all(|candidate| candidate.record_id != private_id)),
        "Commons trace must not contain private records"
    );

    let private = admin::run_search(&env.ctx, &admin, private_params("ESP32 power cut", 10))
        .await
        .unwrap();
    assert!(private.hits.iter().any(|hit| hit.id == private_id));
    assert!(private.hits.iter().all(|hit| hit.id != commons_id));

    let all = admin::run_search(&env.ctx, &admin, all_params("ESP32 power cut", 10))
        .await
        .unwrap();
    assert!(all.hits.iter().any(|hit| hit.id == private_id));
    assert!(all.hits.iter().any(|hit| hit.id == commons_id));

    let mut personal = all_params("ESP32 power cut", 10);
    personal.space = Some("personal".to_owned());
    let personal = admin::run_search(&env.ctx, &admin, personal).await.unwrap();
    assert!(personal.hits.iter().any(|hit| hit.id == private_id));
    assert!(personal.hits.iter().all(|hit| hit.id != commons_id));

    let logs: i64 = sqlx::query_scalar("SELECT count(*) FROM search_logs")
        .fetch_one(env.pool())
        .await
        .unwrap();
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM usage_events")
        .fetch_one(env.pool())
        .await
        .unwrap();
    let reads: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM rate_counters WHERE bucket LIKE 'commons_reads:%'",
    )
    .fetch_one(env.pool())
    .await
    .unwrap();
    assert_eq!(logs, 0, "lab searches must not write query logs");
    assert_eq!(events, 0, "lab searches must not write usage events");
    assert_eq!(reads, 0, "lab searches must not consume read quota");
}

#[sqlx::test(migrations = false)]
async fn search_lab_never_exposes_foreign_private_records(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:foreign-author", "foreign-author").await;
    let foreign_id = write_private(
        &env,
        &author,
        "ESP32 foreign private",
        &long_summary("ESP32 foreign conclusion"),
    )
    .await;

    for params in [
        SearchLabParams::commons("ESP32 foreign private", 10),
        private_params("ESP32 foreign private", 10),
        all_params("ESP32 foreign private", 10),
    ] {
        let result = admin::run_search(&env.ctx, &admin, params).await.unwrap();
        assert!(result.hits.iter().all(|hit| hit.id != foreign_id));
        if let Some(trace) = result.trace {
            assert!(trace.channels.iter().all(|channel| {
                channel
                    .candidates
                    .iter()
                    .all(|candidate| candidate.record_id != foreign_id)
            }));
        }
    }

    let by_id = admin::inspect_expected(
        &env.ctx,
        &admin,
        &foreign_id,
        SearchLabParams::commons("ESP32 foreign private", 10),
    )
    .await
    .unwrap_err();
    let by_link = admin::inspect_expected(
        &env.ctx,
        &admin,
        &format!("http://localhost:8000/r/{foreign_id}"),
        SearchLabParams::commons("ESP32 foreign private", 10),
    )
    .await
    .unwrap_err();
    let missing = admin::inspect_expected(
        &env.ctx,
        &admin,
        "vk_does_not_exist",
        SearchLabParams::commons("ESP32 foreign private", 10),
    )
    .await
    .unwrap_err();
    assert!(matches!(by_id, AppError::NotFound));
    assert!(matches!(by_link, AppError::NotFound));
    assert!(matches!(missing, AppError::NotFound));
    assert_eq!(by_id.code(), missing.code());
    assert_eq!(by_link.code(), missing.code());
    assert!(
        admin::inspect_expected(
            &env.ctx,
            &admin,
            &format!("https://evil.example/r/{foreign_id}"),
            SearchLabParams::commons("ESP32 foreign private", 10),
        )
        .await
        .is_err(),
        "foreign URLs must not be fetched or accepted"
    );
}

#[sqlx::test(migrations = false)]
async fn search_lab_expected_record_accepts_only_safe_local_links(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let private_id = write_private(
        &env,
        &admin,
        "Expected link record",
        &long_summary("Expected link conclusion"),
    )
    .await;
    let params = private_params("quantum banana zzzz", 10);

    for link in [
        format!("/r/{private_id}"),
        format!("http://localhost:8000/r/{private_id}"),
        format!("//localhost:8000/r/{private_id}"),
    ] {
        let inspection = admin::inspect_expected(&env.ctx, &admin, &link, params.clone())
            .await
            .unwrap();
        assert_eq!(inspection.record_id, private_id);
    }

    let overlong_id = format!("vk_{}", "a".repeat(100));
    for rejected in [
        format!("https://other.example/r/{private_id}"),
        format!("//other.example/r/{private_id}"),
        format!("http://user:pass@localhost:8000/r/{private_id}"),
        format!("http://localhost:8000/r/{overlong_id}"),
        format!("/r/{overlong_id}"),
        overlong_id,
        "not-a-record-id".to_owned(),
        "a".repeat(513),
    ] {
        let error = admin::inspect_expected(&env.ctx, &admin, &rejected, params.clone())
            .await
            .unwrap_err();
        assert!(
            matches!(error, AppError::NotFound),
            "unexpected result for {rejected}: {error:?}"
        );
    }
}

#[sqlx::test(migrations = false)]
async fn search_lab_rejects_unbounded_filters(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");

    let mut too_many_tags = SearchLabParams::commons("bounded query", 10);
    too_many_tags.tags = (0..=20).map(|index| format!("tag{index}")).collect();
    assert!(matches!(
        admin::run_search(&env.ctx, &admin, too_many_tags)
            .await
            .unwrap_err(),
        AppError::Validation(_)
    ));

    let mut long_tag = SearchLabParams::commons("bounded query", 10);
    long_tag.tags = vec!["a".repeat(51)];
    assert!(matches!(
        admin::run_search(&env.ctx, &admin, long_tag)
            .await
            .unwrap_err(),
        AppError::Validation(_)
    ));

    let mut long_product = SearchLabParams::commons("bounded query", 10);
    long_product.target_product = Some("p".repeat(101));
    assert!(matches!(
        admin::run_search(&env.ctx, &admin, long_product)
            .await
            .unwrap_err(),
        AppError::Validation(_)
    ));

    let mut long_space = SearchLabParams::commons("bounded query", 10);
    long_space.space = Some("s".repeat(65));
    assert!(matches!(
        admin::run_search(&env.ctx, &admin, long_space)
            .await
            .unwrap_err(),
        AppError::Validation(_)
    ));

    let overlong_id = format!("vk_{}", "a".repeat(100));
    let error = admin::inspect_expected(
        &env.ctx,
        &admin,
        &overlong_id,
        SearchLabParams::commons("bounded query", 10),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AppError::NotFound));
}

#[sqlx::test(migrations = false)]
async fn search_lab_expected_record_marks_failed_channel_degraded(pool: PgPool) {
    let mut env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let record_id = write_private(
        &env,
        &admin,
        "Failed vector record",
        &long_summary("Failed vector conclusion"),
    )
    .await;
    env.ctx = env.ctx.clone().with_embedder(Arc::new(FailingEmbedder));

    let inspection = admin::inspect_expected(
        &env.ctx,
        &admin,
        &record_id,
        private_params("quantum banana zzzz", 10),
    )
    .await
    .unwrap();
    assert_eq!(inspection.vector, admin::ExpectedChannel::Error);
    assert_eq!(inspection.outcome, ExpectedOutcome::Degraded);
    assert!(!inspection.has_embedding);
}

#[sqlx::test(migrations = false)]
async fn trace_metadata_rechecks_visibility_before_serializing(pool: PgPool) {
    let env = Env::new(pool).await;
    let author = env.user("user:meta-author", "meta-author").await;
    let other = env.user("user:meta-other", "meta-other").await;
    let id = publish_commons(
        &env,
        &author,
        "Metadata visibility record",
        &long_summary("Metadata visibility conclusion"),
    )
    .await;
    let ids = vec![id.clone()];
    let spaces = vec!["commons".to_owned()];

    let visible =
        ma3_store::repo::search::summaries_visible(env.pool(), &ids, &spaces, author.user_id())
            .await
            .unwrap();
    assert_eq!(visible.len(), 1);

    sqlx::query("UPDATE records SET status = 'hidden', hidden_at = now() WHERE id = $1")
        .bind(&id)
        .execute(env.pool())
        .await
        .unwrap();
    let hidden =
        ma3_store::repo::search::summaries_visible(env.pool(), &ids, &spaces, author.user_id())
            .await
            .unwrap();
    assert!(
        hidden.is_empty(),
        "hidden rows must not reach trace metadata"
    );
    let legacy = ma3_store::repo::search::summaries(env.pool(), &ids, &spaces)
        .await
        .unwrap();
    assert_eq!(
        legacy.len(),
        1,
        "the unrestricted summary path still sees it"
    );

    let pending = write_commons(
        &env,
        &author,
        "Metadata pending record",
        &long_summary("Metadata pending conclusion"),
    )
    .await;
    let pending_ids = vec![pending];
    let own_pending = ma3_store::repo::search::summaries_visible(
        env.pool(),
        &pending_ids,
        &spaces,
        author.user_id(),
    )
    .await
    .unwrap();
    assert_eq!(own_pending.len(), 1);
    let foreign_pending = ma3_store::repo::search::summaries_visible(
        env.pool(),
        &pending_ids,
        &spaces,
        other.user_id(),
    )
    .await
    .unwrap();
    assert!(foreign_pending.is_empty());
}

#[sqlx::test(migrations = false)]
async fn search_lab_expected_record_reports_scope_tag_status_and_embedding(pool: PgPool) {
    let mut env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:expected-author", "expected-author").await;
    let private_id = write_private(
        &env,
        &admin,
        "ESP32 offline firmware",
        &long_summary("ESP32 offline conclusion"),
    )
    .await;
    env.ctx = env.ctx.clone().with_embedder(Arc::new(FakeEmbedder::new()));

    let outside = admin::inspect_expected(
        &env.ctx,
        &admin,
        &private_id,
        SearchLabParams::commons("quantum banana zzzz", 10),
    )
    .await
    .unwrap();
    assert_eq!(outside.outcome, ExpectedOutcome::OutsideScope);
    assert!(!outside.in_scope);

    let missing_embedding = admin::inspect_expected(
        &env.ctx,
        &admin,
        &format!("/r/{private_id}"),
        private_params("quantum banana zzzz", 10),
    )
    .await
    .unwrap();
    assert_eq!(missing_embedding.outcome, ExpectedOutcome::MissingEmbedding);
    assert!(!missing_embedding.has_embedding);

    let mut tagged = commons_params(
        "ESP32 tagged record",
        &long_summary("ESP32 tagged conclusion"),
    );
    tagged.tags = vec!["esp32".to_owned()];
    let tagged_id = knowledge::write(&env.ctx, &author, tagged)
        .await
        .unwrap()
        .id
        .unwrap();
    publish(&env, &author, &tagged_id).await;
    let mut tag_params = SearchLabParams::commons("ESP32 tagged record", 10);
    tag_params.tags = vec!["docker".to_owned()];
    let tag_mismatch = admin::inspect_expected(&env.ctx, &admin, &tagged_id, tag_params)
        .await
        .unwrap();
    assert_eq!(tag_mismatch.outcome, ExpectedOutcome::TagMismatch);
    assert!(!tag_mismatch.tag_match);

    let hidden_id = publish_commons(
        &env,
        &author,
        "ESP32 hidden status",
        &long_summary("ESP32 hidden conclusion"),
    )
    .await;
    sqlx::query("UPDATE records SET status = 'hidden', hidden_at = now() WHERE id = $1")
        .bind(&hidden_id)
        .execute(env.pool())
        .await
        .unwrap();
    let status_excluded = admin::inspect_expected(
        &env.ctx,
        &admin,
        &hidden_id,
        SearchLabParams::commons("ESP32 hidden status", 10),
    )
    .await
    .unwrap();
    assert_eq!(status_excluded.outcome, ExpectedOutcome::StatusExcluded);
    assert!(!status_excluded.status_searchable);
}

#[sqlx::test(migrations = false)]
async fn search_lab_expected_record_reports_channel_and_limit_reasons(pool: PgPool) {
    let mut env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    env.ctx = env.ctx.clone().with_embedder(Arc::new(FakeEmbedder::new()));

    let threshold_id = write_private(
        &env,
        &admin,
        "Unrelated garden note",
        &long_summary("Unrelated garden conclusion"),
    )
    .await;
    let threshold = admin::inspect_expected(
        &env.ctx,
        &admin,
        &threshold_id,
        private_params("ESP32 power cut", 10),
    )
    .await
    .unwrap();
    assert_eq!(threshold.outcome, ExpectedOutcome::ThresholdMiss);
    assert_eq!(threshold.vector, admin::ExpectedChannel::BelowThreshold);

    env.ctx.embedder = None;
    let top_n = admin::inspect_expected(
        &env.ctx,
        &admin,
        &threshold_id,
        private_params("ESP32 power cut", 10),
    )
    .await
    .unwrap();
    // An absent trigram row below the SQL floor is a threshold miss, not an
    // unqualified top-N miss.
    assert_eq!(top_n.outcome, ExpectedOutcome::ThresholdMiss);
    assert_eq!(top_n.vector, admin::ExpectedChannel::Unconfigured);

    let _slowest = write_private(
        &env,
        &admin,
        "Rank truncation record",
        &long_summary("Rank truncation conclusion"),
    )
    .await;
    env.clock.advance(chrono::Duration::seconds(5));
    let _middle = write_private(
        &env,
        &admin,
        "Rank truncation record",
        &long_summary("Rank truncation conclusion"),
    )
    .await;
    env.clock.advance(chrono::Duration::seconds(5));
    let _newest = write_private(
        &env,
        &admin,
        "Rank truncation record",
        &long_summary("Rank truncation conclusion"),
    )
    .await;

    let full = admin::run_search(
        &env.ctx,
        &admin,
        private_params("Rank truncation record", 20),
    )
    .await
    .unwrap();
    let beyond_first = full
        .trace
        .as_ref()
        .expect("trace is present")
        .ranked
        .iter()
        .find(|candidate| candidate.rank.is_some_and(|rank| rank > 1))
        .map(|candidate| candidate.record_id.clone())
        .expect("at least one record ranks below the first");
    let truncated = admin::inspect_expected(
        &env.ctx,
        &admin,
        &beyond_first,
        private_params("Rank truncation record", 1),
    )
    .await
    .unwrap();
    assert_eq!(truncated.outcome, ExpectedOutcome::BeyondLimit);
}

#[sqlx::test(migrations = false)]
async fn search_lab_expected_record_reports_clearly_wrong_removal(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:supersede-author", "supersede-author").await;
    let old_id = publish_commons(
        &env,
        &author,
        "Superseded lab record",
        &long_summary("Superseded lab conclusion"),
    )
    .await;
    let mut replacement = commons_params(
        "Replacement lab record",
        &long_summary("Replacement lab conclusion"),
    );
    replacement.links = vec![LinkSpec {
        kind: LinkKind::Supersedes,
        target_id: RecordId::new(old_id.clone()),
    }];
    let new_id = knowledge::write(&env.ctx, &author, replacement)
        .await
        .unwrap()
        .id
        .unwrap();
    publish(&env, &author, &new_id).await;

    let inspection = admin::inspect_expected(
        &env.ctx,
        &admin,
        &old_id,
        SearchLabParams::commons("Superseded lab record", 10),
    )
    .await
    .unwrap();
    assert_eq!(inspection.outcome, ExpectedOutcome::ClearlyWrong);
}

#[sqlx::test(migrations = false)]
async fn search_lab_labels_are_commons_only_and_validated(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:label-author", "label-author").await;
    let private_id = write_private(
        &env,
        &author,
        "UniqueLabToken private",
        &long_summary("UniqueLabToken private conclusion"),
    )
    .await;
    let commons_id = publish_commons(
        &env,
        &author,
        "UniqueLabToken commons",
        &long_summary("UniqueLabToken commons conclusion"),
    )
    .await;
    let pending_id = write_commons(
        &env,
        &author,
        "UniqueLabToken pending",
        &long_summary("UniqueLabToken pending conclusion"),
    )
    .await;

    admin::save_judgment(
        &env.ctx,
        &admin,
        Scope::Commons,
        "UniqueLabToken",
        &commons_id,
        3,
    )
    .await
    .unwrap();
    let private_label = admin::save_judgment(
        &env.ctx,
        &admin,
        Scope::Commons,
        "UniqueLabToken",
        &private_id,
        2,
    )
    .await
    .unwrap_err();
    assert!(matches!(private_label, AppError::NotFound));
    let pending_label = admin::save_judgment(
        &env.ctx,
        &admin,
        Scope::Commons,
        "UniqueLabToken",
        &pending_id,
        2,
    )
    .await
    .unwrap_err();
    assert!(matches!(pending_label, AppError::NotFound));
    let missing_label = admin::save_judgment(
        &env.ctx,
        &admin,
        Scope::Commons,
        "UniqueLabToken",
        "vk_missing",
        2,
    )
    .await
    .unwrap_err();
    assert!(matches!(missing_label, AppError::NotFound));

    let long_query = "x".repeat(2_001);
    let too_long = admin::save_judgment(
        &env.ctx,
        &admin,
        Scope::Commons,
        &long_query,
        &commons_id,
        2,
    )
    .await
    .unwrap_err();
    assert!(matches!(too_long, AppError::Validation(_)));
    let secret = admin::save_judgment(
        &env.ctx,
        &admin,
        Scope::Commons,
        "AKIAIOSFODNN7EXAMPLE",
        &commons_id,
        2,
    )
    .await
    .unwrap_err();
    assert!(matches!(secret, AppError::SecretDetected(_)));

    let evaluation = admin::evaluation(&env.ctx, &admin).await.unwrap();
    assert_eq!(evaluation.queries.len(), 1);
    assert!(evaluation.mean_ndcg5.unwrap_or(0.0) > 0.0);
}

#[sqlx::test(migrations = false)]
async fn search_lab_rejects_non_admins(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let plain = env.user("user:plain", "plain").await;
    let denied = admin::run_search(&env.ctx, &plain, SearchLabParams::commons("anything", 5))
        .await
        .unwrap_err();
    assert!(matches!(denied, AppError::NotFound));
}

#[sqlx::test(migrations = false)]
async fn trace_candidates_do_not_change_normal_search_results(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:trace-author", "trace-author").await;
    let _id = publish_commons(
        &env,
        &author,
        "Trace comparison record",
        &long_summary("Trace comparison conclusion"),
    )
    .await;

    let normal = knowledge::search(
        &env.ctx,
        &admin,
        knowledge::SearchParams {
            query: "Trace comparison record".to_owned(),
            scope: Scope::Commons,
            space: None,
            tags: Vec::new(),
            target_product: None,
            limit: 20,
        },
    )
    .await
    .unwrap();
    let lab = admin::run_search(
        &env.ctx,
        &admin,
        SearchLabParams::commons("Trace comparison record", 20),
    )
    .await
    .unwrap();
    let normal_ids: Vec<&str> = normal.results.iter().map(|hit| hit.id.as_str()).collect();
    let lab_ids: Vec<&str> = lab.hits.iter().map(|hit| hit.id.as_str()).collect();
    assert_eq!(normal_ids, lab_ids);
    assert!(lab.trace.is_some());
}

#[sqlx::test(migrations = false)]
async fn abuse_scan_creates_signals_and_is_idempotent_per_day(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let scanner = env.user("user:scanner", "scanner").await;
    sqlx::query(
        r#"
        INSERT INTO records
            (id, space_id, author_id, status, title, summary, outcome, size_bytes,
             content_hash, search_text, published_at)
        SELECT 'vk_abuse_' || g, 'commons', $1, 'published', 'Abuse seed ' || g,
               'A seeded conclusion used only by the abuse scan test.', 'info', 40,
               'hash' || g, 'abuse seed ' || g, now()
        FROM generate_series(1, 2001) AS g
        "#,
    )
    .bind(scanner.user_id())
    .execute(env.pool())
    .await
    .unwrap();
    let ids: Vec<String> = (1..=2001).map(|i| format!("vk_abuse_{i}")).collect();
    sqlx::query(
        "INSERT INTO search_logs (user_id, query, scope, result_ids, latency_ms) \
         VALUES ($1, 'abuse seed query', 'commons', $2, 1)",
    )
    .bind(scanner.user_id())
    .bind(&ids)
    .execute(env.pool())
    .await
    .unwrap();

    let day = env.clock.now().date_naive();
    let first = admin::scan_day(&env.ctx, day).await.unwrap();
    assert_eq!(first.record_read_signals, 1);
    assert_eq!(first.enumeration_signals, 1);
    let count_after_first: i64 =
        sqlx::query_scalar("SELECT count(*) FROM abuse_signals WHERE user_id = $1")
            .bind(scanner.user_id())
            .fetch_one(env.pool())
            .await
            .unwrap();
    assert_eq!(count_after_first, 2);

    let second = admin::scan_day(&env.ctx, day).await.unwrap();
    assert_eq!(second, first);
    let count_after_second: i64 =
        sqlx::query_scalar("SELECT count(*) FROM abuse_signals WHERE user_id = $1")
            .bind(scanner.user_id())
            .fetch_one(env.pool())
            .await
            .unwrap();
    assert_eq!(count_after_second, 2, "rerun must not duplicate signals");

    let users = admin::search_users(&env.ctx, &admin, "scanner")
        .await
        .unwrap();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].signal_count, 2);
    assert!(users[0].signal_kinds.contains(&"record_reads".to_owned()));
}

fn case_input(query: &str, expectation: &str) -> admin::CaseInput {
    admin::CaseInput {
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

#[sqlx::test(migrations = false)]
async fn search_lab_manual_missed_record_and_case_reuse(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:case-author", "case-author").await;
    let record_id = publish_commons(
        &env,
        &author,
        "ManualCaseToken missing record",
        &long_summary("ManualCaseToken missed conclusion"),
    )
    .await;

    let case = admin::save_case(
        &env.ctx,
        &admin,
        case_input("zzzz-no-live-result ManualCaseToken", "match"),
    )
    .await
    .unwrap();
    assert_eq!(case.intent, "find_record");
    assert_eq!(case.category, "missed_recall");

    let label = admin::save_label(
        &env.ctx,
        &admin,
        Scope::Commons,
        &case.id,
        &format!("/r/{record_id}"),
        3,
        "expected record was not recalled",
    )
    .await
    .unwrap();
    assert_eq!(label.relevance, 3);
    assert_eq!(
        label.title.as_deref(),
        Some("ManualCaseToken missing record")
    );

    let again = admin::save_case(
        &env.ctx,
        &admin,
        case_input("zzzz-no-live-result ManualCaseToken", "match"),
    )
    .await
    .unwrap();
    assert_eq!(again.id, case.id, "same query+filters reuses the case");

    admin::save_label(
        &env.ctx,
        &admin,
        Scope::Commons,
        &case.id,
        &record_id,
        2,
        "updated",
    )
    .await
    .unwrap();
    let cases = admin::cases(&env.ctx, &admin).await.unwrap();
    let stored = cases.iter().find(|row| row.id == case.id).unwrap();
    assert_eq!(stored.labels.len(), 1, "upsert must not duplicate labels");
    assert_eq!(stored.labels[0].relevance, 2);
    assert_eq!(stored.labels[0].reason, "updated");

    assert!(
        admin::save_label(
            &env.ctx,
            &admin,
            Scope::Commons,
            &case.id,
            &record_id,
            3,
            "delete me"
        )
        .await
        .is_ok()
    );
    let label_id = admin::cases(&env.ctx, &admin)
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.id == case.id)
        .unwrap()
        .labels[0]
        .id
        .clone();
    admin::delete_label(&env.ctx, &admin, Scope::Commons, &label_id)
        .await
        .unwrap();
    let cases = admin::cases(&env.ctx, &admin).await.unwrap();
    assert!(
        cases
            .iter()
            .find(|row| row.id == case.id)
            .unwrap()
            .labels
            .is_empty()
    );
}

#[sqlx::test(migrations = false)]
async fn search_lab_rejects_private_context_secrets_and_invalid_enums(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");

    let mut private = case_input("shared query", "match");
    private.scope = Scope::Private;
    assert!(matches!(
        admin::save_case(&env.ctx, &admin, private)
            .await
            .unwrap_err(),
        AppError::Validation(_)
    ));

    let mut bad_intent = case_input("shared query", "match");
    bad_intent.intent = "not-an-intent".to_owned();
    assert!(matches!(
        admin::save_case(&env.ctx, &admin, bad_intent)
            .await
            .unwrap_err(),
        AppError::Validation(_)
    ));

    let mut secret_product = case_input("shared query", "match");
    secret_product.target_product = Some("AKIAIOSFODNN7EXAMPLE".to_owned());
    assert!(matches!(
        admin::save_case(&env.ctx, &admin, secret_product)
            .await
            .unwrap_err(),
        AppError::SecretDetected(_)
    ));

    let long_query = "x".repeat(2_001);
    assert!(matches!(
        admin::save_case(&env.ctx, &admin, case_input(&long_query, "match"))
            .await
            .unwrap_err(),
        AppError::Validation(_)
    ));

    let case = admin::save_case(
        &env.ctx,
        &admin,
        case_input("NoMatchContradictionToken", "no_match"),
    )
    .await
    .unwrap();
    let author = env
        .user("user:contradiction-author", "contradiction-author")
        .await;
    let record_id = publish_commons(
        &env,
        &author,
        "NoMatchContradictionToken record",
        &long_summary("NoMatchContradictionToken conclusion"),
    )
    .await;
    assert!(matches!(
        admin::save_label(
            &env.ctx,
            &admin,
            Scope::Commons,
            &case.id,
            &record_id,
            2,
            "positive"
        )
        .await
        .unwrap_err(),
        AppError::Validation(_)
    ));
    let mut contradiction = case_input("NoMatchContradictionToken", "match");
    contradiction.limit = 10;
    let positive_case = admin::save_case(&env.ctx, &admin, contradiction)
        .await
        .unwrap();
    admin::save_label(
        &env.ctx,
        &admin,
        Scope::Commons,
        &positive_case.id,
        &record_id,
        3,
        "positive",
    )
    .await
    .unwrap();
    let mut contradictory_update = case_input("NoMatchContradictionToken", "no_match");
    contradictory_update.limit = 10;
    assert!(matches!(
        admin::save_case(&env.ctx, &admin, contradictory_update)
            .await
            .unwrap_err(),
        AppError::Validation(_)
    ));
    assert!(matches!(
        admin::save_label(
            &env.ctx,
            &admin,
            Scope::Commons,
            &positive_case.id,
            &record_id,
            3,
            "AKIAIOSFODNN7EXAMPLE"
        )
        .await
        .unwrap_err(),
        AppError::SecretDetected(_)
    ));

    let label = admin::save_label(
        &env.ctx,
        &admin,
        Scope::Commons,
        &positive_case.id,
        &record_id,
        3,
        "direct",
    )
    .await
    .unwrap();
    let plain = env.user("user:plain-case", "plain-case").await;
    assert!(matches!(
        admin::save_case(&env.ctx, &plain, case_input("unauthorized", "match"))
            .await
            .unwrap_err(),
        AppError::NotFound
    ));
    assert!(matches!(
        admin::save_label(
            &env.ctx,
            &plain,
            Scope::Commons,
            &positive_case.id,
            &record_id,
            3,
            ""
        )
        .await
        .unwrap_err(),
        AppError::NotFound
    ));
    assert!(matches!(
        admin::delete_label(&env.ctx, &plain, Scope::Commons, &label.id)
            .await
            .unwrap_err(),
        AppError::NotFound
    ));
}

#[sqlx::test(migrations = false)]
async fn search_lab_stale_labels_need_review_and_hide_metadata(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:stale-author", "stale-author").await;
    let record_id = publish_commons(
        &env,
        &author,
        "StaleLabToken record",
        &long_summary("StaleLabToken conclusion"),
    )
    .await;
    let case = admin::save_case(
        &env.ctx,
        &admin,
        case_input("StaleLabToken record", "match"),
    )
    .await
    .unwrap();
    admin::save_label(
        &env.ctx,
        &admin,
        Scope::Commons,
        &case.id,
        &record_id,
        3,
        "valid",
    )
    .await
    .unwrap();

    sqlx::query("UPDATE records SET status = 'hidden', hidden_at = now() WHERE id = $1")
        .bind(&record_id)
        .execute(env.pool())
        .await
        .unwrap();

    let cases = admin::cases(&env.ctx, &admin).await.unwrap();
    let stored = cases.iter().find(|row| row.id == case.id).unwrap();
    assert!(stored.needs_review, "stale label must mark the case");
    assert_eq!(stored.review_reason, "stale_label");
    let label = &stored.labels[0];
    assert!(label.stale);
    assert!(label.title.is_none());
    assert!(label.record_id.is_none(), "hidden metadata must not leak");
    assert!(
        ma3_app::eval::run(&env.ctx).await.is_err(),
        "a stale-only dataset is not evaluable"
    );

    sqlx::query("UPDATE records SET status = 'published', hidden_at = NULL WHERE id = $1")
        .bind(&record_id)
        .execute(env.pool())
        .await
        .unwrap();
    let cases = admin::cases(&env.ctx, &admin).await.unwrap();
    let stored = cases.iter().find(|row| row.id == case.id).unwrap();
    assert!(!stored.needs_review);
    assert!(!stored.labels[0].stale);
    assert!(ma3_app::eval::run(&env.ctx).await.is_ok());
}

#[sqlx::test(migrations = false)]
async fn eval_no_match_false_returns_and_top_five_coverage(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:eval-author", "eval-author").await;
    let first = publish_commons(
        &env,
        &author,
        "CoverageProbeToken alpha",
        &long_summary("CoverageProbeToken first conclusion"),
    )
    .await;
    let _second = publish_commons(
        &env,
        &author,
        "CoverageProbeToken beta",
        &long_summary("CoverageProbeToken second conclusion"),
    )
    .await;

    let mut positive = case_input("CoverageProbeToken", "match");
    positive.limit = 10;
    let positive_case = admin::save_case(&env.ctx, &admin, positive).await.unwrap();
    admin::save_label(
        &env.ctx,
        &admin,
        Scope::Commons,
        &positive_case.id,
        &first,
        3,
        "direct",
    )
    .await
    .unwrap();

    let mut no_match = case_input("CoverageProbeToken", "no_match");
    no_match.limit = 20;
    admin::save_case(&env.ctx, &admin, no_match).await.unwrap();

    sqlx::query("DELETE FROM search_logs")
        .execute(env.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM usage_events")
        .execute(env.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM rate_counters")
        .execute(env.pool())
        .await
        .unwrap();

    let report = ma3_app::eval::run(&env.ctx).await.unwrap();
    assert_eq!(report.positive_cases, 1);
    assert_eq!(report.no_match_cases, 1);
    assert_eq!(report.pending_cases, 0);
    assert_eq!(report.no_match_false_return_rate, Some(1.0));
    assert!(report.mean_ndcg5.unwrap_or(0.0) > 0.0);
    assert_eq!(report.hit_rate, Some(1.0));
    let positive_score = report
        .queries
        .iter()
        .find(|row| row.case_id == positive_case.id)
        .unwrap();
    assert_eq!(positive_score.known_top5, 1);
    assert!(positive_score.displayed_top5 > positive_score.known_top5);
    assert_eq!(
        positive_score.coverage,
        Some(1.0 / positive_score.displayed_top5 as f64)
    );
    let unknown = positive_score
        .results
        .iter()
        .find(|row| row.relevance.is_none())
        .expect("unlabelled results are represented as unknown, not zero");
    assert!(unknown.rank >= 1);

    let logs: i64 = sqlx::query_scalar("SELECT count(*) FROM search_logs")
        .fetch_one(env.pool())
        .await
        .unwrap();
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM usage_events")
        .fetch_one(env.pool())
        .await
        .unwrap();
    let reads: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM rate_counters WHERE bucket LIKE 'commons_reads:%'",
    )
    .fetch_one(env.pool())
    .await
    .unwrap();
    assert_eq!(logs, 0, "evaluation must not write query logs");
    assert_eq!(events, 0, "evaluation must not write usage events");
    assert_eq!(reads, 0, "evaluation must not consume read quota");
}

#[sqlx::test(migrations = false)]
async fn eval_excludes_pending_and_rejects_empty_datasets(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    assert!(
        ma3_app::eval::run(&env.ctx).await.is_err(),
        "an empty evaluation set must fail explicitly"
    );

    let author = env.user("user:pending-author", "pending-author").await;
    let record_id = publish_commons(
        &env,
        &author,
        "PendingProbeToken record",
        &long_summary("PendingProbeToken conclusion"),
    )
    .await;
    let mut pending = case_input("PendingProbeToken", "unreviewed");
    pending.limit = 20;
    let case = admin::save_case(&env.ctx, &admin, pending).await.unwrap();
    admin::save_label(
        &env.ctx,
        &admin,
        Scope::Commons,
        &case.id,
        &record_id,
        0,
        "irrelevant",
    )
    .await
    .unwrap();
    assert!(
        ma3_app::eval::run(&env.ctx).await.is_err(),
        "all-zero unreviewed cases stay pending, not confirmed negatives"
    );

    sqlx::query("UPDATE search_judgments SET relevance = 3 WHERE case_id = $1")
        .bind(&case.id)
        .execute(env.pool())
        .await
        .unwrap();
    let report = ma3_app::eval::run(&env.ctx).await.unwrap();
    assert_eq!(report.positive_cases, 1);
    assert_eq!(report.pending_cases, 0);
}

#[sqlx::test(migrations = false)]
async fn eval_rejects_critical_failures_and_embedding_failures(pool: PgPool) {
    let mut env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:critical-author", "critical-author").await;
    let record_id = publish_commons(
        &env,
        &author,
        "CriticalProbeToken record",
        &long_summary("CriticalProbeToken conclusion"),
    )
    .await;

    let mut critical = case_input("CriticalProbeToken", "no_match");
    critical.critical = true;
    critical.limit = 20;
    let case = admin::save_case(&env.ctx, &admin, critical).await.unwrap();
    let error = ma3_app::eval::run(&env.ctx)
        .await
        .expect_err("critical no-match must not pass");
    assert!(
        matches!(&error, AppError::Validation(fields) if fields.iter().any(|field| field.message.contains("critical no-match"))),
        "unexpected error: {error:?}"
    );
    admin::delete_label(&env.ctx, &admin, Scope::Commons, "missing")
        .await
        .ok();
    sqlx::query("DELETE FROM search_judgments WHERE case_id = $1")
        .bind(&case.id)
        .execute(env.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE search_lab_cases SET critical = false WHERE id = $1")
        .bind(&case.id)
        .execute(env.pool())
        .await
        .unwrap();

    let mut positive = case_input("CriticalProbeToken", "match");
    positive.limit = 10;
    positive.critical = true;
    let positive_case = admin::save_case(&env.ctx, &admin, positive).await.unwrap();
    admin::save_label(
        &env.ctx,
        &admin,
        Scope::Commons,
        &positive_case.id,
        &record_id,
        3,
        "direct",
    )
    .await
    .unwrap();
    env.ctx = env.ctx.clone().with_embedder(Arc::new(FailingEmbedder));
    let error = ma3_app::eval::run(&env.ctx)
        .await
        .expect_err("configured embedding failures must fail the run");
    assert!(
        matches!(&error, AppError::Validation(fields) if fields.iter().any(|field| field.message.contains("vector channel"))),
        "unexpected error: {error:?}"
    );
    env.ctx.embedder = None;
    let report = ma3_app::eval::run(&env.ctx).await.unwrap();
    assert_eq!(report.positive_cases, 1);
    assert_eq!(report.no_match_cases, 1);
}

#[sqlx::test(migrations = false)]
async fn web_and_cli_evaluation_use_the_same_report(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:same-author", "same-author").await;
    let record_id = publish_commons(
        &env,
        &author,
        "SameReportToken record",
        &long_summary("SameReportToken conclusion"),
    )
    .await;
    let case = admin::save_case(&env.ctx, &admin, case_input("SameReportToken", "match"))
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

    let cli = ma3_app::eval::run(&env.ctx).await.unwrap();
    let web = admin::evaluation(&env.ctx, &admin).await.unwrap();
    assert_eq!(web, cli);
}

#[sqlx::test(migrations = false)]
async fn shared_knowledge_gaps_never_include_private_or_mixed_queries(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:gap-author", "gap-author").await;
    let now = env.clock.now() - chrono::Duration::seconds(1);
    for (query, scope) in [
        ("GapProbeToken common", "commons"),
        ("GapProbeToken private", "private"),
        ("GapProbeToken mixed", "all"),
    ] {
        ma3_store::repo::search_logs::insert(
            env.pool(),
            author.user_id(),
            None,
            query,
            scope,
            &[],
            3,
            now,
        )
        .await
        .unwrap();
    }

    let gaps = ma3_app::insights::knowledge_gaps(
        &env.ctx,
        env.clock.now() - chrono::Duration::days(30),
        env.clock.now(),
        20,
    )
    .await
    .unwrap();
    let queries: Vec<&str> = gaps.iter().map(|gap| gap.query.as_str()).collect();
    assert_eq!(queries, vec!["gapprobetoken common"]);
    assert!(!queries.iter().any(|query| query.contains("private")));
    assert!(!queries.iter().any(|query| query.contains("mixed")));

    let lab_gaps = admin::knowledge_gaps(&env.ctx, &admin, 20).await.unwrap();
    assert_eq!(lab_gaps.len(), 1);
    assert_eq!(lab_gaps[0].query, "gapprobetoken common");
}

#[sqlx::test(migrations = false)]
async fn search_lab_canonicalizes_filters_and_scans_notes(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");

    let mut first = case_input("CanonicalProbeToken", "match");
    first.tags = vec![
        "ESP32".to_owned(),
        " esp32 ".to_owned(),
        "Docker".to_owned(),
    ];
    first.target_product = Some(" ESP32 ".to_owned());
    first.note = "ESP32 power-cut behaviour is expected to match.".to_owned();
    let case = admin::save_case(&env.ctx, &admin, first).await.unwrap();
    assert_eq!(case.tags, vec!["docker".to_owned(), "esp32".to_owned()]);
    assert_eq!(case.target_product.as_deref(), Some("esp32"));
    assert_eq!(case.note, "ESP32 power-cut behaviour is expected to match.");

    let mut equivalent = case_input("CanonicalProbeToken", "match");
    equivalent.tags = vec!["docker".to_owned(), "esp32".to_owned()];
    equivalent.target_product = Some("esp32".to_owned());
    let again = admin::save_case(&env.ctx, &admin, equivalent)
        .await
        .unwrap();
    assert_eq!(again.id, case.id, "canonical filters share one case");

    let mut secret_note = case_input("CanonicalSecretNote", "match");
    secret_note.note = "AKIAIOSFODNN7EXAMPLE".to_owned();
    assert!(matches!(
        admin::save_case(&env.ctx, &admin, secret_note)
            .await
            .unwrap_err(),
        AppError::SecretDetected(_)
    ));

    let mut long_note = case_input("CanonicalLongNote", "match");
    long_note.note = "n".repeat(2_001);
    assert!(matches!(
        admin::save_case(&env.ctx, &admin, long_note)
            .await
            .unwrap_err(),
        AppError::Validation(_)
    ));
}

#[sqlx::test(migrations = false)]
async fn search_lab_positive_labels_must_satisfy_filters_and_hit_at_five(pool: PgPool) {
    let env = with_admins(Env::new(pool).await, "user:admin");
    let _admin_user = env.user("user:admin", "admin").await;
    let admin = admin_actor("user:admin");
    let author = env.user("user:filter-author", "filter-author").await;

    let mut excluded = commons_params(
        "FilteredPositiveToken excluded",
        &long_summary("FilteredPositiveToken excluded conclusion"),
    );
    excluded.tags = vec!["other".to_owned()];
    excluded.target = Some(ma3_core::model::Target {
        product: "otherproduct".to_owned(),
        component: None,
    });
    let excluded_id = knowledge::write(&env.ctx, &author, excluded)
        .await
        .unwrap()
        .id
        .unwrap();
    publish(&env, &author, &excluded_id).await;

    let mut matching = commons_params(
        "FilteredPositiveToken matching",
        &long_summary("FilteredPositiveToken matching conclusion"),
    );
    matching.tags = vec!["RequiredTag".to_owned()];
    matching.target = Some(ma3_core::model::Target {
        product: "RÉQUIREDProduct".to_owned(),
        component: None,
    });
    let matching_id = knowledge::write(&env.ctx, &author, matching)
        .await
        .unwrap()
        .id
        .unwrap();
    publish(&env, &author, &matching_id).await;

    let mut filtered = case_input("FilteredPositiveToken", "match");
    filtered.tags = vec!["requiredtag".to_owned()];
    filtered.target_product = Some("réquiredproduct".to_owned());
    let case = admin::save_case(&env.ctx, &admin, filtered.clone())
        .await
        .unwrap();
    assert!(matches!(
        admin::save_label(
            &env.ctx,
            &admin,
            Scope::Commons,
            &case.id,
            &excluded_id,
            3,
            ""
        )
        .await
        .unwrap_err(),
        AppError::Validation(_)
    ));

    let label = admin::save_label(
        &env.ctx,
        &admin,
        Scope::Commons,
        &case.id,
        &matching_id,
        1,
        "topic only",
    )
    .await
    .unwrap();
    assert_eq!(label.relevance, 1);
    let inspected = admin::inspect_expected(
        &env.ctx,
        &admin,
        &matching_id,
        SearchLabParams {
            query: filtered.query.clone(),
            scope: Scope::Commons,
            space: None,
            tags: filtered.tags.clone(),
            target_product: filtered.target_product.clone(),
            limit: filtered.limit,
        },
    )
    .await
    .unwrap();
    assert!(
        inspected.target_match,
        "product case matching must agree with search"
    );
    assert_eq!(inspected.outcome, ExpectedOutcome::Included);
    let cases = admin::cases(&env.ctx, &admin).await.unwrap();
    let stored = cases.iter().find(|row| row.id == case.id).unwrap();
    assert!(stored.needs_review);
    assert_eq!(stored.review_reason, "no_hit_label");

    let mut critical = filtered;
    critical.critical = true;
    admin::save_case(&env.ctx, &admin, critical).await.unwrap();
    let error = ma3_app::eval::run(&env.ctx)
        .await
        .expect_err("a critical relevance-1-only match case cannot pass");
    assert!(
        matches!(&error, AppError::Validation(fields) if fields.iter().any(|field| field.message.contains("relevance>=2"))),
        "unexpected error: {error:?}"
    );
}
