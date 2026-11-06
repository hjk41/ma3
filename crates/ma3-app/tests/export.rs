mod common;

use common::*;
use ma3_app::error::AppError;
use ma3_app::knowledge::export::{self, ExportKind};
use ma3_app::knowledge::{self, AttestParams, AttestVerdict, WriteParams, WriteScope};
use ma3_app::org;
use ma3_core::model::{LinkKind, LinkSpec, OrgRole, RecordId};
use serde_json::Value;
use sqlx::PgPool;

async fn export_json(ctx: &ma3_app::context::AppCtx, plan: export::ExportPlan) -> Value {
    let bytes = export::collect(export::stream_export(ctx.clone(), plan))
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[sqlx::test(migrations = false)]
async fn personal_export_contains_full_records_links_and_attestations(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;

    let first = write_private(
        &env,
        &alice,
        "个人导出第一条记录",
        &long_summary("导出结论一"),
    )
    .await;
    let second = knowledge::write(
        &env.ctx,
        &alice,
        WriteParams {
            links: vec![LinkSpec {
                kind: LinkKind::DerivedFrom,
                target_id: RecordId::new(first.clone()),
            }],
            ..write_params("个人导出第二条记录", &long_summary("导出结论二"))
        },
    )
    .await
    .unwrap()
    .id
    .unwrap();
    knowledge::attest(
        &env.ctx,
        &alice,
        AttestParams {
            record_id: second.clone(),
            verdict: AttestVerdict::Confirm,
            note: Some("I applied it".to_owned()),
            reason: None,
            environment: serde_json::Map::new(),
            evidence: Vec::new(),
            search_id: None,
        },
    )
    .await
    .unwrap();

    // Hidden records are still included for the owner, with the flag set.
    sqlx::query("UPDATE records SET status = 'hidden' WHERE id = $1")
        .bind(&first)
        .execute(env.pool())
        .await
        .unwrap();

    // A Commons record must never leak into the personal export.
    let commons = publish_commons(
        &env,
        &alice,
        "公共空间导出不应包含",
        &long_summary("公共记录"),
    )
    .await;

    let plan = export::plan_personal(&env.ctx, &alice).await.unwrap();
    assert_eq!(plan.kind, ExportKind::Personal);
    assert!(plan.filename.starts_with("ma3-export-personal-"));
    let json = export_json(&env.ctx, plan).await;

    assert_eq!(json["format"], "ma3.export.v1");
    assert_eq!(json["space"]["kind"], "personal");
    let records = json["records"].as_array().unwrap();
    assert_eq!(records.len(), 2);
    let hidden = records
        .iter()
        .find(|record| record["id"] == first.as_str())
        .expect("hidden record present");
    assert_eq!(hidden["hidden"], true);
    assert_eq!(hidden["status"], "hidden");
    assert_eq!(hidden["author"], "alice");
    assert!(hidden["steps"].is_array());
    assert!(hidden["environment"].is_object());

    let links = json["links"].as_array().unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0]["source_id"], second.as_str());
    assert_eq!(links[0]["target_id"], first.as_str());
    assert_eq!(links[0]["kind"], "derived_from");

    let attestations = json["attestations"].as_array().unwrap();
    assert_eq!(attestations.len(), 1);
    assert_eq!(attestations[0]["record_id"], second.as_str());
    assert_eq!(attestations[0]["verdict"], "confirm");
    assert_eq!(attestations[0]["author"], "alice");

    let serialized = json.to_string();
    assert!(!serialized.contains(&commons), "Commons record leaked");
    assert!(!serialized.contains("公共空间导出不应包含"));
}

#[sqlx::test(migrations = false)]
async fn personal_export_is_rate_limited_to_five_per_hour(pool: PgPool) {
    let env = Env::new(pool).await;
    let alice = env.user("user:alice", "alice").await;
    for _ in 0..5 {
        export::plan_personal(&env.ctx, &alice).await.unwrap();
    }
    let error = export::plan_personal(&env.ctx, &alice).await.unwrap_err();
    assert!(matches!(error, AppError::RateLimited { .. }), "{error:?}");
}

#[sqlx::test(migrations = false)]
async fn org_export_is_owner_only(pool: PgPool) {
    let env = Env::new(pool).await;
    let owner = env.user("user:owner", "owner").await;
    let member = env.user("user:member", "member").await;
    let outsider = env.user("user:outsider", "outsider").await;
    org::create_org(&env.ctx, &owner, "Export Org", "export-org")
        .await
        .unwrap();
    let invite = org::create_invite(&env.ctx, &owner, "export-org", OrgRole::Member, 1, None)
        .await
        .unwrap();
    org::accept_invite(&env.ctx, &member, &invite.token)
        .await
        .unwrap();

    knowledge::write(
        &env.ctx,
        &member,
        WriteParams {
            space: Some("export-org".to_owned()),
            scope: WriteScope::Private,
            ..write_params("组织导出记录", &long_summary("组织导出结论"))
        },
    )
    .await
    .unwrap();

    let plan = export::plan_org(&env.ctx, &owner, "export-org")
        .await
        .unwrap();
    assert_eq!(plan.kind, ExportKind::Org);
    let json = export_json(&env.ctx, plan).await;
    assert_eq!(json["space"]["kind"], "org");
    assert_eq!(json["space"]["handle"], "export-org");
    assert_eq!(json["records"].as_array().unwrap().len(), 1);

    let member_error = export::plan_org(&env.ctx, &member, "export-org")
        .await
        .unwrap_err();
    assert!(
        matches!(member_error, AppError::Forbidden),
        "{member_error:?}"
    );

    let outsider_error = export::plan_org(&env.ctx, &outsider, "export-org")
        .await
        .unwrap_err();
    assert!(
        matches!(outsider_error, AppError::NotFound),
        "{outsider_error:?}"
    );
}
