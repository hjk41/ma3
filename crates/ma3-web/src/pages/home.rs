//! Signed-in landing page (`/home`).

use askama::Template;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use ma3_app::context::AppCtx;
use ma3_app::home::{self, CredentialKind};

use crate::middleware::AuthContext;

use super::LangQuery;
use super::base::{PageBase, format_time, is_session, login_redirect, page_base};

#[derive(Debug, Clone)]
struct RecordView {
    id: String,
    title: String,
    status: String,
    status_label: String,
    outcome: String,
    outcome_label: String,
    space_name: String,
    created: String,
}

#[derive(Debug, Clone)]
struct PendingView {
    id: String,
    title: String,
    publish_at: String,
}

#[derive(Debug, Clone)]
struct AttestationView {
    record_id: String,
    record_title: String,
    verdict: String,
    verdict_label: String,
    attester: String,
    at: String,
}

#[derive(Debug, Clone)]
struct CredentialView {
    kind: String,
    name: String,
    default_space: String,
    last_used: String,
    used: bool,
    revoked: bool,
}

#[derive(Template)]
#[template(path = "home.html")]
struct HomePage {
    base: PageBase,
    records: Vec<RecordView>,
    pending: Vec<PendingView>,
    attestations: Vec<AttestationView>,
    reputation: u32,
    credentials: Vec<CredentialView>,
}

/// `GET /home`.
pub async fn page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
) -> Response {
    let Some(actor) = auth.0.filter(is_session) else {
        return login_redirect("/home");
    };
    let base = page_base(&ctx, &headers, query.lang.as_deref(), Some(&actor)).await;
    let summary = match home::summary(&ctx, &actor).await {
        Ok(summary) => summary,
        Err(error) => {
            return super::base::error_page(
                base,
                &error,
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            );
        }
    };
    let records = summary
        .records
        .into_iter()
        .map(|row| RecordView {
            id: row.id,
            title: row.title,
            status: row.status.clone(),
            status_label: base.t.t(&format!("record.status.{}", row.status)),
            outcome_label: base.t.t(&format!("record.outcome.{}", row.outcome)),
            outcome: row.outcome,
            space_name: row.space_name,
            created: format_time(Some(row.created_at), ""),
        })
        .collect();
    let pending = summary
        .pending
        .into_iter()
        .map(|row| PendingView {
            id: row.id,
            title: row.title,
            publish_at: format_time(row.publish_at, &base.t.t("common.none")),
        })
        .collect();
    let attestations = summary
        .attestations
        .into_iter()
        .map(|row| AttestationView {
            record_id: row.record_id,
            record_title: row.record_title,
            verdict: row.verdict.clone(),
            verdict_label: base.t.t(&format!("record.{}", row.verdict)),
            attester: row.attester,
            at: format_time(Some(row.at), ""),
        })
        .collect();
    let credentials = summary
        .credentials
        .into_iter()
        .map(|row| CredentialView {
            kind: base
                .t
                .t(match row.kind {
                    CredentialKind::ApiKey => "home.credential_api_key",
                    CredentialKind::OAuth => "home.credential_oauth",
                })
                .to_owned(),
            name: if row.name.trim().is_empty() {
                base.t.t("common.none")
            } else {
                row.name
            },
            default_space: if row.default_space.is_empty() {
                base.t.t("common.none")
            } else {
                row.default_space
            },
            last_used: format_time(row.last_used_at, &base.t.t("common.never")),
            used: row.last_used_at.is_some(),
            revoked: row.revoked,
        })
        .collect();
    super::render(&HomePage {
        base,
        records,
        pending,
        attestations,
        reputation: summary.reputation,
        credentials,
    })
}
