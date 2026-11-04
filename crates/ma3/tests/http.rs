use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use sqlx::PgPool;
use tower::ServiceExt;

#[sqlx::test(migrations = false)]
async fn healthz_is_ok(pool: PgPool) {
    let app = ma3::server::router(pool);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["status"], "ok");
    assert!(value["version"].is_string());
}

#[sqlx::test(migrations = false)]
async fn readyz_is_ok_after_migrate(pool: PgPool) {
    ma3_store::migrate(&pool).await.unwrap();
    let app = ma3::server::router(pool);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/readyz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["status"], "ok");
    assert_eq!(value["db_ok"], true);
    assert_eq!(
        value["migrations_applied"].as_i64(),
        Some(ma3_store::migration_count())
    );
}

#[sqlx::test(migrations = false)]
async fn readyz_is_unavailable_before_migrate(pool: PgPool) {
    let app = ma3::server::router(pool);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/readyz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["status"], "unavailable");
    assert_eq!(value["migrations_applied"], 0);
}
