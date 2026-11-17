#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use chrono::{DateTime, Duration, Utc};
use ma3_app::actor::{Credential, RequestActor};
use ma3_app::context::AppCtx;
use ma3_app::knowledge::{
    self, ManageAction, ManageParams, Scope, SearchParams, WriteParams, WriteScope,
};
use ma3_app::ports::Clock;
use ma3_core::model::{Outcome, RecordStatus};
use ma3_core::policy::Actor;
use ma3_store::repo::spaces;
use sqlx::PgPool;

#[derive(Clone)]
pub struct TestClock(Arc<Mutex<DateTime<Utc>>>);

impl TestClock {
    pub fn new(now: DateTime<Utc>) -> Self {
        // Microseconds, like Postgres (Linux clocks have nanoseconds).
        Self(Arc::new(Mutex::new(chrono::SubsecRound::trunc_subsecs(
            now, 6,
        ))))
    }

    pub fn advance(&self, duration: Duration) {
        let mut now = self.0.lock().unwrap();
        *now += duration;
    }

    pub fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
}

impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        self.now()
    }
}

pub struct Env {
    pub ctx: AppCtx,
    pub clock: TestClock,
}

impl Env {
    pub async fn new(pool: PgPool) -> Self {
        ma3_store::migrate(&pool).await.unwrap();
        let clock = TestClock::new(Utc::now());
        let ctx = AppCtx::with_clock(pool, Arc::new(clock.clone()));
        Self { ctx, clock }
    }

    pub fn pool(&self) -> &PgPool {
        &self.ctx.pool
    }

    pub async fn user(&self, id: &str, display_name: &str) -> RequestActor {
        let public_id = ma3_app::ids::new_id("u_");
        sqlx::query(
            "INSERT INTO users (id, public_id, display_name) VALUES ($1, $2, $3) \
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(id)
        .bind(&public_id)
        .bind(display_name)
        .execute(self.pool())
        .await
        .unwrap();
        let space_id = format!("sp_{display_name}");
        spaces::ensure_personal_space(self.pool(), id, &space_id)
            .await
            .unwrap();
        actor(id)
    }
}

pub fn actor(user_id: &str) -> RequestActor {
    RequestActor {
        actor: Actor {
            user_id: user_id.into(),
            banned: false,
            is_platform_admin: false,
            restriction: None,
        },
        credential: Credential::Session {
            session_id: format!("session-{user_id}"),
        },
        client: Some("test@1.0".to_owned()),
        default_space_id: None,
    }
}

pub fn write_params(title: &str, summary: &str) -> WriteParams {
    WriteParams {
        title: title.to_owned(),
        summary: summary.to_owned(),
        outcome: Outcome::Resolved,
        scope: WriteScope::Private,
        space: None,
        applicable_if: Vec::new(),
        not_applicable_if: Vec::new(),
        steps: Vec::new(),
        evidence: Vec::new(),
        tags: Vec::new(),
        target_product: None,
        target_component: None,
        environment: serde_json::Map::new(),
        links: Vec::new(),
        idempotency_key: None,
        dry_run: false,
        confirm_new: false,
        search_id: None,
    }
}

pub fn commons_params(title: &str, summary: &str) -> WriteParams {
    WriteParams {
        scope: WriteScope::Commons,
        ..write_params(title, summary)
    }
}

pub async fn write_private(env: &Env, who: &RequestActor, title: &str, summary: &str) -> String {
    let result = knowledge::write(&env.ctx, who, write_params(title, summary))
        .await
        .unwrap();
    assert_eq!(result.status, Some(RecordStatus::Published));
    result.id.unwrap()
}

pub async fn write_commons(env: &Env, who: &RequestActor, title: &str, summary: &str) -> String {
    let result = knowledge::write(&env.ctx, who, commons_params(title, summary))
        .await
        .unwrap();
    assert_eq!(result.status, Some(RecordStatus::Pending));
    result.id.unwrap()
}

pub async fn publish(env: &Env, who: &RequestActor, record_id: &str) {
    let result = knowledge::manage(
        &env.ctx,
        who,
        ManageParams {
            record_id: record_id.to_owned(),
            action: ManageAction::Publish,
            fields: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(result.status.as_deref(), Some("published"));
}

pub async fn publish_commons(env: &Env, who: &RequestActor, title: &str, summary: &str) -> String {
    let id = write_commons(env, who, title, summary).await;
    publish(env, who, &id).await;
    id
}

pub async fn search_ids(env: &Env, who: &RequestActor, query: &str, scope: Scope) -> Vec<String> {
    knowledge::search(
        &env.ctx,
        who,
        SearchParams {
            query: query.to_owned(),
            scope,
            space: None,
            tags: Vec::new(),
            target_product: None,
            target_component: None,
            limit: 20,
        },
    )
    .await
    .unwrap()
    .results
    .into_iter()
    .map(|hit| hit.id)
    .collect()
}

pub async fn set_counter(pool: &PgPool, subject: &str, bucket: &str, count: i32) {
    sqlx::query(
        "INSERT INTO rate_counters (subject, bucket, count, expires_at) \
         VALUES ($1, $2, $3, now() + interval '2 days') \
         ON CONFLICT (subject, bucket) DO UPDATE SET count = EXCLUDED.count",
    )
    .bind(subject)
    .bind(bucket)
    .bind(count)
    .execute(pool)
    .await
    .unwrap();
}

pub fn day_bucket(prefix: &str, at: DateTime<Utc>) -> String {
    format!(
        "{prefix}:{:04}{:02}{:02}",
        chrono::Datelike::year(&at),
        chrono::Datelike::month(&at),
        chrono::Datelike::day(&at)
    )
}

pub async fn record_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM records")
        .fetch_one(pool)
        .await
        .unwrap()
}

pub fn long_summary(prefix: &str) -> String {
    format!("{prefix}：这是用于测试的详细结论，包含足够的字符数来通过校验。")
}

/// A unit vector whose cosine similarity to `v` is `cosine`.
pub fn vector_with_cosine(v: &[f32], cosine: f64) -> Vec<f32> {
    let (index, _) = v
        .iter()
        .enumerate()
        .min_by(|left, right| left.1.abs().total_cmp(&right.1.abs()))
        .unwrap();
    let along = f64::from(v[index]);
    let mut orthogonal = vec![0.0f64; v.len()];
    for (position, value) in v.iter().enumerate() {
        orthogonal[position] = -along * f64::from(*value);
    }
    orthogonal[index] += 1.0;
    let norm = orthogonal
        .iter()
        .map(|value| value * value)
        .sum::<f64>()
        .sqrt();
    assert!(norm > 1e-9);
    let perpendicular = (1.0 - cosine * cosine).max(0.0).sqrt();
    let mut out: Vec<f32> = v
        .iter()
        .enumerate()
        .map(|(position, value)| {
            (cosine * f64::from(*value) + perpendicular * orthogonal[position] / norm) as f32
        })
        .collect();
    let norm = out
        .iter()
        .map(|value| f64::from(*value) * f64::from(*value))
        .sum::<f64>()
        .sqrt();
    for value in &mut out {
        *value = (f64::from(*value) / norm) as f32;
    }
    out
}
