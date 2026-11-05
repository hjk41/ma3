//! HTTP server assembly, migration/readiness endpoints and background workers.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use ma3_app::adapters::{LogMailer, OidcProvider, PaddleOptions, PaddleProvider, ResendMailer};
use ma3_app::context::AppCtx;
use ma3_app::jobs::{self, JobRegistry, Worker, WorkerConfig};
use ma3_app::ports::{IdentityProvider, Mailer};
use ma3_store::db;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::EnvFilter;

use crate::config::Config;

/// Build the HTTP router from a bare pool (tests and simple embedders).
pub fn router(pool: PgPool) -> Router {
    router_with_ctx(AppCtx::new(pool))
}

/// Build the complete router: health endpoints plus the web layer.
pub fn router_with_ctx(ctx: AppCtx) -> Router {
    let health = Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .with_state(ctx.clone());
    health
        .merge(ma3_web::router(ctx))
        .layer(axum::middleware::from_fn(
            ma3_web::middleware::crawler::block_disallowed,
        ))
        .layer(axum::middleware::from_fn(
            ma3_web::middleware::metrics::http_metrics,
        ))
}

async fn healthz(State(ctx): State<AppCtx>) -> Json<Value> {
    let version = ctx
        .config
        .service_version
        .clone()
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
    Json(json!({
        "status": "ok",
        "version": version,
    }))
}

async fn readyz(State(state): State<AppCtx>) -> impl IntoResponse {
    let expected_migrations = ma3_store::migration_count();
    let expected_latest = ma3_store::latest_migration_version();

    match db::readiness(&state.pool).await {
        Ok(readiness)
            if readiness.db_ok
                && readiness.migrations_applied == expected_migrations
                && readiness.latest_version == expected_latest =>
        {
            (
                StatusCode::OK,
                Json(json!({
                    "status": "ok",
                    "db_ok": readiness.db_ok,
                    "migrations_applied": readiness.migrations_applied,
                    "latest_version": readiness.latest_version,
                    "expected_migrations": expected_migrations,
                })),
            )
        }
        Ok(readiness) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "status": "unavailable",
                "db_ok": readiness.db_ok,
                "migrations_applied": readiness.migrations_applied,
                "latest_version": readiness.latest_version,
                "expected_migrations": expected_migrations,
                "expected_latest_version": expected_latest,
            })),
        ),
        Err(err) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "status": "unavailable",
                "db_ok": false,
                "error": err.to_string(),
            })),
        ),
    }
}

/// Configure structured or pretty logging.
pub fn init_tracing(json: bool) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    if json {
        builder.json().init();
    } else {
        builder.pretty().init();
    }
}

/// Run the HTTP server plus background worker and scheduler until shutdown.
pub async fn serve(config: Config) -> anyhow::Result<()> {
    let pool = db::connect(&config.database_url, config.db_max_connections).await?;

    let token = CancellationToken::new();
    let mut ctx = AppCtx::new(pool.clone()).with_config(config.app_config()?);
    if let Some(idp) = build_idp(&config)? {
        ctx = ctx.with_idp(idp);
    }
    if let Some(embedder) = build_embedder(&config) {
        ctx = ctx.with_embedder(embedder);
    }
    if let Some(payment) = build_payment(&config) {
        ctx = ctx.with_payment(payment);
    }
    ctx = ctx.with_mailer(build_mailer(&config)?);

    let mut registry = JobRegistry::new();
    jobs::register_builtins(&mut registry);
    let registry = Arc::new(registry);
    let job_kinds: Vec<&'static str> = registry.kinds().collect();

    let worker_config = WorkerConfig {
        worker_id: format!("ma3-{}", std::process::id()),
        batch_size: i64::try_from(config.worker_concurrency).unwrap_or(10),
        concurrency: config.worker_concurrency,
        ..WorkerConfig::default()
    };
    let worker = Worker::new(ctx.clone(), registry, worker_config);
    let worker_token = token.clone();
    let worker_task = tokio::spawn(async move { worker.run(worker_token).await });

    let scheduler_token = token.clone();
    let scheduler_pool = pool.clone();
    let scheduler_task =
        tokio::spawn(async move { jobs::run_scheduler(scheduler_pool, scheduler_token).await });

    let reputation_token = token.clone();
    let reputation_pool = pool.clone();
    let reputation_task = tokio::spawn(async move {
        ma3_app::knowledge::jobs::run_scheduler(reputation_pool, reputation_token).await
    });

    let metrics_token = token.clone();
    let metrics_pool = pool.clone();
    let metrics_task =
        tokio::spawn(
            async move { refresh_job_gauges(metrics_pool, metrics_token, job_kinds).await },
        );

    let app = router_with_ctx(ctx);
    let listener = tokio::net::TcpListener::bind(config.bind).await?;
    tracing::info!(
        bind = %config.bind,
        mode = ?config.mode,
        worker_concurrency = config.worker_concurrency,
        "ma3 listening"
    );

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    tracing::info!("shutdown signal received");
    token.cancel();
    let _ = worker_task.await;
    let _ = scheduler_task.await;
    let _ = reputation_task.await;
    let _ = metrics_task.await;

    Ok(())
}

/// Refresh `ma3_jobs_pending{kind}` from the jobs table every 30 seconds.
async fn refresh_job_gauges(
    pool: PgPool,
    token: CancellationToken,
    known_kinds: Vec<&'static str>,
) {
    loop {
        match ma3_store::repo::jobs::pending_counts(&pool).await {
            Ok(counts) => {
                for kind in &known_kinds {
                    ma3_app::metrics::set_jobs_pending(kind, 0);
                }
                for (kind, pending) in counts {
                    ma3_app::metrics::set_jobs_pending(&kind, pending);
                }
            }
            Err(error) => tracing::error!(error = %error, "failed to refresh job gauges"),
        }
        tokio::select! {
            _ = token.cancelled() => break,
            _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
        }
    }
}

/// Build the configured embedding provider, or `None` (lexical-only) when it is
/// absent or unusable. Shared by `serve`, `migrate-v1` and `reembed`.
pub fn build_embedder(config: &Config) -> Option<Arc<dyn ma3_app::ports::Embedder>> {
    let embedding = config.embedding.as_ref()?;
    match ma3_app::adapters::DashScopeEmbedder::new(
        &embedding.base_url,
        embedding.api_key.clone(),
        embedding.model.clone(),
        usize::from(embedding.dim),
    ) {
        Ok(embedder) => Some(Arc::new(embedder)),
        Err(error) => {
            tracing::warn!(error = %error, "embedding provider is not usable; running lexical-only");
            None
        }
    }
}

/// Build the configured transactional mailer (logging by default).
pub fn build_mailer(config: &Config) -> anyhow::Result<Arc<dyn Mailer>> {
    let Some(mail) = config.mail.as_ref() else {
        return Ok(Arc::new(LogMailer::new()));
    };
    if mail.provider == "resend" {
        let mailer = ResendMailer::new(mail.api_key.clone(), mail.from.clone(), None)?;
        return Ok(Arc::new(mailer));
    }
    Ok(Arc::new(LogMailer::new()))
}

/// Build the configured payment provider. Billing is disabled when Paddle is
/// not configured (self-host default).
pub fn build_payment(config: &Config) -> Option<Arc<dyn ma3_app::ports::PaymentProvider>> {
    let paddle = config.paddle.as_ref()?;
    let options = PaddleOptions {
        api_key: paddle.api_key.clone(),
        webhook_secret: paddle.webhook_secret.clone().unwrap_or_default(),
        client_token: paddle.client_token.clone().unwrap_or_default(),
        environment: paddle.env.clone(),
        base_url: paddle.base_url.clone(),
        product_id: paddle.product_id.clone(),
        team_usd_month: paddle.team_usd_month.clone(),
        team_usd_year: paddle.team_usd_year.clone(),
        team_cny_month: paddle.team_cny_month.clone(),
        team_cny_year: paddle.team_cny_year.clone(),
        prepaid_cny_month: paddle.prepaid_cny_month.clone(),
        prepaid_cny_year: paddle.prepaid_cny_year.clone(),
    };
    match PaddleProvider::new(options) {
        Ok(provider) => Some(Arc::new(provider)),
        Err(error) => {
            tracing::warn!(error = %error, "payment provider is not usable; billing disabled");
            None
        }
    }
}

fn build_idp(config: &Config) -> anyhow::Result<Option<Arc<dyn IdentityProvider>>> {
    if let Some(authing) = &config.authing {
        return Ok(Some(Arc::new(OidcProvider::new(
            &authing.issuer,
            &authing.client_id,
            &authing.client_secret,
            "authing",
        )?)));
    }
    if let Some(oidc) = &config.oidc {
        return Ok(Some(Arc::new(OidcProvider::new(
            &oidc.issuer,
            &oidc.client_id,
            &oidc.client_secret,
            "oidc",
        )?)));
    }
    Ok(None)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %err, "failed to listen for ctrl-c");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => tracing::error!(error = %err, "failed to listen for SIGTERM"),
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}
