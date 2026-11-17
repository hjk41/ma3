mod common;

use common::*;
use ma3_app::error::AppError;
use ma3_app::knowledge::{
    self, AttestParams, AttestVerdict, EditFields, ManageAction, ManageParams,
};
use ma3_core::model::{FlagReason, LinkKind, LinkSpec, RecordId, RecordStatus, Verdict};
use sqlx::PgPool;

fn attest_params(record_id: &str, verdict: AttestVerdict) -> AttestParams {
    AttestParams {
        record_id: record_id.to_owned(),
        verdict,
        note: None,
        reason: None,
        environment: serde_json::Map::new(),
        evidence: Vec::new(),
        search_id: None,
    }
}

#[sqlx::test(migrations = false)]
async fn attest_upsert_clear_and_flag_dedupe(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;
    let record_id = publish_commons(&env, &alice, "确认记录标题", &long_summary("确认结论")).await;

    let confirmed = knowledge::attest(
        &env.ctx,
        &bob,
        attest_params(&record_id, AttestVerdict::Confirm),
    )
    .await
    .unwrap();
    assert_eq!(confirmed.attestations.confirm, 1);
    assert_eq!(confirmed.mine, Some(Verdict::Confirm));

    let refuted = knowledge::attest(
        &env.ctx,
        &bob,
        attest_params(&record_id, AttestVerdict::Refute),
    )
    .await
    .unwrap();
    assert_eq!(refuted.attestations.confirm, 0);
    assert_eq!(refuted.attestations.refute, 1);
    assert_eq!(refuted.mine, Some(Verdict::Refute));

    let cleared = knowledge::attest(
        &env.ctx,
        &bob,
        attest_params(&record_id, AttestVerdict::Clear),
    )
    .await
    .unwrap();
    assert_eq!(cleared.attestations.refute, 0);
    assert_eq!(cleared.mine, None);

    let events: i64 =
        sqlx::query_scalar("SELECT count(*) FROM attestation_events WHERE record_id = $1")
            .bind(&record_id)
            .fetch_one(env.pool())
            .await
            .unwrap();
    assert_eq!(events, 3);

    let mut flag = attest_params(&record_id, AttestVerdict::Flag);
    flag.reason = Some(FlagReason::Spam);
    flag.note = Some("spam content".to_owned());
    let first = knowledge::attest(&env.ctx, &bob, flag.clone())
        .await
        .unwrap();
    let second = knowledge::attest(&env.ctx, &bob, flag).await.unwrap();
    assert!(first.flag_id.is_some());
    assert_eq!(first.flag_id, second.flag_id);
    let flags: i64 = sqlx::query_scalar("SELECT count(*) FROM flags WHERE record_id = $1")
        .bind(&record_id)
        .fetch_one(env.pool())
        .await
        .unwrap();
    assert_eq!(flags, 1);
}

#[sqlx::test(migrations = false)]
async fn flag_requires_reason_and_note(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let bob = env.user("user:bob", "bob").await;
    let record_id = publish_commons(&env, &alice, "举报记录标题", &long_summary("举报结论")).await;

    let error = knowledge::attest(
        &env.ctx,
        &bob,
        attest_params(&record_id, AttestVerdict::Flag),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AppError::Validation(_)));
}

#[sqlx::test(migrations = false)]
async fn edit_pending_record_resets_publish_at(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    let id = write_commons(&env, &alice, "待编辑记录标题", &long_summary("待编辑结论")).await;
    let before = knowledge::get(&env.ctx, &alice, &id).await.unwrap();

    env.clock.advance(chrono::Duration::hours(1));
    let result = knowledge::manage(
        &env.ctx,
        &alice,
        ManageParams {
            record_id: id.clone(),
            action: ManageAction::Edit,
            fields: Some(EditFields {
                title: Some("编辑后的记录标题".to_owned()),
                ..EditFields::default()
            }),
        },
    )
    .await
    .unwrap();
    assert_eq!(result.status.as_deref(), Some("pending"));

    let after = knowledge::get(&env.ctx, &alice, &id).await.unwrap();
    assert_eq!(after.title, "编辑后的记录标题");
    assert!(after.publish_at > before.publish_at);
    assert_eq!(after.status, RecordStatus::Pending);
}

#[sqlx::test(migrations = false)]
async fn delete_removes_record_and_leaves_tombstones(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    let target = write_private(&env, &alice, "被引用记录标题", &long_summary("被引用结论")).await;
    let mut params = write_params("引用记录标题", &long_summary("引用结论"));
    params.links = vec![LinkSpec {
        kind: LinkKind::DerivedFrom,
        target_id: RecordId::new(target.clone()),
    }];
    let source = knowledge::write(&env.ctx, &alice, params)
        .await
        .unwrap()
        .id
        .unwrap();

    knowledge::manage(
        &env.ctx,
        &alice,
        ManageParams {
            record_id: target.clone(),
            action: ManageAction::Delete,
            fields: None,
        },
    )
    .await
    .unwrap();

    let error = knowledge::get(&env.ctx, &alice, &target).await.unwrap_err();
    assert!(matches!(error, AppError::NotFound));

    let view = knowledge::get(&env.ctx, &alice, &source).await.unwrap();
    let tombstone = view
        .links_out
        .iter()
        .find(|link| link.target_id == target)
        .expect("incoming link must remain as a tombstone");
    assert!(tombstone.title.is_none());
}

#[sqlx::test(migrations = false)]
async fn share_copies_record_to_commons_and_rejects_commons_source(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    let private_id = write_private(
        &env,
        &alice,
        "待分享私有记录",
        &long_summary("待分享的私有结论"),
    )
    .await;
    let result = knowledge::manage(
        &env.ctx,
        &alice,
        ManageParams {
            record_id: private_id.clone(),
            action: ManageAction::Share,
            fields: None,
        },
    )
    .await
    .unwrap();
    let shared_id = result.new_record_id.unwrap();
    assert_eq!(result.status.as_deref(), Some("pending"));

    let shared = knowledge::get(&env.ctx, &alice, &shared_id).await.unwrap();
    assert_eq!(shared.space.kind, ma3_core::model::SpaceKind::Commons);
    assert!(
        shared
            .links_out
            .iter()
            .any(|link| link.kind == LinkKind::DerivedFrom && link.target_id == private_id)
    );

    publish(&env, &alice, &shared_id).await;

    // The derived_from edge must not leak the private original to other users.
    let bob = env.user("user:bob", "bob").await;
    let response = knowledge::search(
        &env.ctx,
        &bob,
        ma3_app::knowledge::SearchParams {
            query: "待分享私有记录".to_owned(),
            scope: ma3_app::knowledge::Scope::All,
            space: None,
            tags: Vec::new(),
            target_product: None,
            target_component: None,
            limit: 20,
        },
    )
    .await
    .unwrap();
    let hit = response
        .results
        .iter()
        .find(|hit| hit.id == shared_id)
        .expect("shared record should be visible to other users");
    assert!(hit.links.derived_from.is_empty());

    let error = knowledge::manage(
        &env.ctx,
        &alice,
        ManageParams {
            record_id: shared_id,
            action: ManageAction::Share,
            fields: None,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AppError::InvalidState(_)), "got {error:?}");
}
