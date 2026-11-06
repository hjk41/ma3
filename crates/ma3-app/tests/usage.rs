mod common;

use common::*;
use ma3_app::knowledge::{self, AttestParams, AttestVerdict, WriteParams, WriteScope};
use ma3_app::org;
use ma3_app::usage;
use ma3_core::model::OrgRole;
use ma3_store::repo::search_logs;
use sqlx::PgPool;

async fn write_org(
    env: &Env,
    who: &ma3_app::actor::RequestActor,
    slug: &str,
    title: &str,
) -> String {
    knowledge::write(
        &env.ctx,
        who,
        WriteParams {
            space: Some(slug.to_owned()),
            scope: WriteScope::Private,
            ..write_params(title, &long_summary(title))
        },
    )
    .await
    .unwrap()
    .id
    .unwrap()
}

async fn attest(
    env: &Env,
    who: &ma3_app::actor::RequestActor,
    record_id: &str,
    verdict: AttestVerdict,
) {
    knowledge::attest(
        &env.ctx,
        who,
        AttestParams {
            record_id: record_id.to_owned(),
            verdict,
            note: Some("tested in this environment".to_owned()),
            reason: None,
            environment: serde_json::Map::new(),
            evidence: Vec::new(),
            search_id: None,
        },
    )
    .await
    .unwrap();
}

#[sqlx::test(migrations = false)]
async fn rollup_counts_searches_hits_writes_and_attestations(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let member1 = env.user("user:member1", "member1").await;
    let member2 = env.user("user:member2", "member2").await;
    let outsider = env.user("user:outsider", "outsider").await;
    let created = org::create_org(&env.ctx, &owner, "Usage Org", "usage-org")
        .await
        .unwrap();
    for member in [&member1, &member2] {
        let invite = org::create_invite(&env.ctx, &owner, "usage-org", OrgRole::Member, 1, None)
            .await
            .unwrap();
        org::accept_invite(&env.ctx, member, &invite.token)
            .await
            .unwrap();
    }

    let first = write_org(&env, &member1, "usage-org", "团队复用的第一条记录").await;
    let second = write_org(&env, &member1, "usage-org", "团队复用的第二条记录").await;
    attest(&env, &member2, &first, AttestVerdict::Confirm).await;
    attest(&env, &owner, &second, AttestVerdict::Refute).await;

    let now = env.clock.now();
    let credential = "session:test";
    search_logs::insert(
        env.pool(),
        member1.user_id(),
        Some(credential),
        "first query",
        "private",
        std::slice::from_ref(&first),
        12,
        now,
    )
    .await
    .unwrap();
    search_logs::insert(
        env.pool(),
        member2.user_id(),
        Some(credential),
        "second query",
        "private",
        &[],
        8,
        now,
    )
    .await
    .unwrap();
    search_logs::insert(
        env.pool(),
        owner.user_id(),
        Some(credential),
        "third query",
        "private",
        &[first.clone(), second.clone()],
        20,
        now,
    )
    .await
    .unwrap();
    // Non-member searches never contribute to the org's numbers.
    search_logs::insert(
        env.pool(),
        outsider.user_id(),
        Some(credential),
        "outsider query",
        "private",
        std::slice::from_ref(&first),
        9,
        now,
    )
    .await
    .unwrap();

    let day = now.date_naive();
    let written = usage::rollup_day(&env.ctx, day).await.unwrap();
    assert_eq!(written, 1);

    let row: (i32, i32, i32, i32, i32, i32, i32, i32) = sqlx::query_as(
        "SELECT searches, org_hits, distinct_records, reuses, writes, confirmations, \
                refutations, active_users \
         FROM org_usage_daily WHERE org_id = $1 AND day = $2",
    )
    .bind(&created.id)
    .bind(day)
    .fetch_one(env.pool())
    .await
    .unwrap();
    assert_eq!(row.0, 3, "searches by members");
    assert_eq!(row.1, 2, "searches with an org hit");
    assert_eq!(row.2, 2, "distinct org records returned");
    assert_eq!(row.3, 1, "reuses (one confirmation)");
    assert_eq!(row.4, 2, "records written");
    assert_eq!(row.5, 1, "confirmations");
    assert_eq!(row.6, 1, "refutations");
    assert_eq!(row.7, 3, "active members");

    let value = usage::team_value(&env.ctx, &member2, "usage-org")
        .await
        .unwrap();
    assert!(value.has_data());
    assert_eq!(value.searches, 3);
    assert_eq!(value.org_hits, 2);
    assert!((value.reuse_rate - 2.0 / 3.0).abs() < 1e-9);
    assert_eq!(value.writes, 2);
    assert_eq!(value.confirmations, 1);
    assert_eq!(value.refutations, 1);
    assert!(value.top_records.iter().any(|record| record.id == first));
    assert!(
        value
            .contributors
            .iter()
            .any(|person| person.display_name == "member1"
                && person.public_id.starts_with("u_")
                && person.count == 2)
    );
}

#[sqlx::test(migrations = false)]
async fn rollup_range_backfills_every_day(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    org::create_org(&env.ctx, &owner, "Backfill Org", "backfill-org")
        .await
        .unwrap();
    let today = env.clock.now().date_naive();
    let from = today - chrono::Duration::days(2);
    let written = usage::rollup_range(&env.ctx, from, today).await.unwrap();
    assert_eq!(written, 3);
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM org_usage_daily")
        .fetch_one(env.pool())
        .await
        .unwrap();
    assert_eq!(total, 3);
}
