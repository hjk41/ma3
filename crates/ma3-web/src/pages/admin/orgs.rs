//! Platform-administrator organization pages (`/admin/orgs`).

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use ma3_app::admin::{self, AdminOrgDetail};
use ma3_app::context::AppCtx;
use ma3_app::error::AppError;
use serde::Deserialize;

use crate::middleware::AuthContext;

use crate::pages::base::{
    PageBase, error_message, format_time, is_session, login_redirect, page_base, parse_expiry,
};
use crate::pages::render;

#[derive(Debug, Deserialize, Default)]
pub struct AdminQuery {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub saved: Option<String>,
}

#[allow(clippy::result_large_err)]
pub(crate) fn require_admin_actor(
    auth: AuthContext,
    path: &str,
) -> Result<ma3_app::actor::RequestActor, Response> {
    match auth.0 {
        Some(actor) if is_session(&actor) => Ok(actor),
        _ => Err(login_redirect(path)),
    }
}

pub(crate) async fn not_found(
    ctx: &AppCtx,
    headers: &HeaderMap,
    lang: Option<&str>,
    actor: &ma3_app::actor::RequestActor,
) -> Response {
    let base = page_base(ctx, headers, lang, Some(actor)).await;
    crate::pages::base::error_page(base, &AppError::NotFound, StatusCode::NOT_FOUND)
}

fn state_label(base: &PageBase, state: ma3_core::model::OrgState) -> String {
    base.t
        .t(&format!("orgs.state.{}", state.as_str()))
        .to_owned()
}

fn plan_label(base: &PageBase, plan: Option<&str>) -> String {
    match plan {
        Some(plan) => base.t.t(&format!("billing.plan.{plan}")),
        None => base.t.t("common.none"),
    }
}

fn optional_text(base: &PageBase, value: Option<&str>) -> String {
    value
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| base.t.t("common.none"))
}

#[derive(Debug, Clone)]
struct AdminOrgView {
    slug: String,
    name: String,
    state_code: String,
    state_label: String,
    plan_label: String,
    billing_mode: String,
    seats: String,
    members: i64,
    period_end: String,
    provider: String,
    provider_subscription: String,
}

#[derive(Template)]
#[template(path = "admin_orgs.html")]
struct AdminOrgsPage {
    base: PageBase,
    orgs: Vec<AdminOrgView>,
    query: String,
}

/// `GET /admin/orgs`.
pub async fn list_page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<AdminQuery>,
    auth: AuthContext,
) -> Response {
    let actor = match require_admin_actor(auth, "/admin/orgs") {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let search = query.q.as_deref().unwrap_or("").trim().to_owned();
    let rows = match admin::list_orgs(
        &ctx,
        &actor,
        if search.is_empty() {
            None
        } else {
            Some(search.as_str())
        },
    )
    .await
    {
        Ok(rows) => rows,
        Err(AppError::NotFound) => {
            return not_found(&ctx, &headers, query.lang.as_deref(), &actor).await;
        }
        Err(error) => {
            return crate::pages::base::error_page(
                page_base(&ctx, &headers, query.lang.as_deref(), Some(&actor)).await,
                &error,
                StatusCode::INTERNAL_SERVER_ERROR,
            );
        }
    };
    let base = page_base(&ctx, &headers, query.lang.as_deref(), Some(&actor)).await;
    let orgs = rows
        .iter()
        .map(|org| AdminOrgView {
            slug: org.slug.clone(),
            name: org.name.clone(),
            state_code: org.state.as_str().to_owned(),
            state_label: state_label(&base, org.state),
            plan_label: plan_label(&base, org.plan.as_deref()),
            billing_mode: optional_text(&base, org.billing_mode.as_deref()),
            seats: org
                .seats
                .map(|seats| seats.to_string())
                .unwrap_or_else(|| base.t.t("common.none")),
            members: org.members,
            period_end: format_time(org.current_period_end, &base.t.t("common.none")),
            provider: optional_text(&base, org.provider.as_deref()),
            provider_subscription: optional_text(&base, org.provider_subscription_id.as_deref()),
        })
        .collect();
    render(&AdminOrgsPage {
        base,
        orgs,
        query: search,
    })
}

#[derive(Debug, Clone)]
struct AdminMemberView {
    public_id: String,
    display_name: String,
    role: String,
    records: i64,
}

#[derive(Template)]
#[template(path = "admin_org.html")]
struct AdminOrgPage {
    base: PageBase,
    org: AdminOrgView,
    org_id: String,
    created: String,
    trial_ends: String,
    provider_customer: String,
    members: Vec<AdminMemberView>,
    can_edit_manual: bool,
    manual_block_reason: String,
    seats: i32,
    period_end_input: String,
    status: String,
    trial_end_input: String,
    error: String,
    saved: bool,
}

fn date_input(value: Option<chrono::DateTime<chrono::Utc>>) -> String {
    value
        .map(|value| value.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

fn detail_view(base: &PageBase, detail: &AdminOrgDetail) -> (AdminOrgView, String, String, String) {
    let org = &detail.org;
    let view = AdminOrgView {
        slug: org.slug.clone(),
        name: org.name.clone(),
        state_code: org.state.as_str().to_owned(),
        state_label: state_label(base, org.state),
        plan_label: plan_label(base, org.plan.as_deref()),
        billing_mode: optional_text(base, org.billing_mode.as_deref()),
        seats: org
            .seats
            .map(|seats| seats.to_string())
            .unwrap_or_else(|| base.t.t("common.none")),
        members: org.members,
        period_end: format_time(org.current_period_end, &base.t.t("common.none")),
        provider: optional_text(base, org.provider.as_deref()),
        provider_subscription: optional_text(base, org.provider_subscription_id.as_deref()),
    };
    (
        view,
        format_time(Some(org.created_at), ""),
        format_time(org.trial_ends_at, &base.t.t("common.none")),
        optional_text(base, org.provider_customer_id.as_deref()),
    )
}

#[allow(clippy::too_many_arguments)]
async fn render_detail(
    ctx: &AppCtx,
    actor: &ma3_app::actor::RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    slug: &str,
    error: String,
    saved: bool,
) -> Response {
    let detail = match admin::org_detail(ctx, actor, slug).await {
        Ok(detail) => detail,
        Err(AppError::NotFound) => return not_found(ctx, headers, lang, actor).await,
        Err(error) => {
            return crate::pages::base::error_page(
                page_base(ctx, headers, lang, Some(actor)).await,
                &error,
                StatusCode::INTERNAL_SERVER_ERROR,
            );
        }
    };
    let base = page_base(ctx, headers, lang, Some(actor)).await;
    let (org, created, trial_ends, provider_customer) = detail_view(&base, &detail);
    let page = AdminOrgPage {
        base,
        org_id: detail.org.id.clone(),
        seats: detail.org.seats.unwrap_or(2),
        period_end_input: date_input(detail.org.current_period_end),
        status: detail
            .org
            .status
            .clone()
            .unwrap_or_else(|| "active".to_owned()),
        trial_end_input: date_input(detail.org.trial_ends_at),
        created,
        trial_ends,
        provider_customer,
        members: detail
            .members
            .iter()
            .map(|member| AdminMemberView {
                public_id: member.public_id.clone(),
                display_name: member.display_name.clone(),
                role: member.role.clone(),
                records: member.records,
            })
            .collect(),
        can_edit_manual: detail.can_edit_manual,
        manual_block_reason: detail.manual_block_reason.unwrap_or_default(),
        org,
        error,
        saved,
    };
    render(&page)
}

/// `GET /admin/orgs/{slug}`.
pub async fn detail_page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<AdminQuery>,
    Path(slug): Path<String>,
    auth: AuthContext,
) -> Response {
    let actor = match require_admin_actor(auth, &format!("/admin/orgs/{slug}")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    render_detail(
        &ctx,
        &actor,
        &headers,
        query.lang.as_deref(),
        &slug,
        String::new(),
        query.saved.as_deref() == Some("1"),
    )
    .await
}

#[derive(Debug, Deserialize)]
pub struct ManualBillingForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub seats: String,
    #[serde(default)]
    pub period_end: String,
    #[serde(default)]
    pub status: String,
}

/// `POST /admin/orgs/{slug}/billing`.
pub async fn save_manual(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    auth: AuthContext,
    Form(form): Form<ManualBillingForm>,
) -> Response {
    let actor = match require_admin_actor(auth, &format!("/admin/orgs/{slug}")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let seats = match form.seats.trim().parse::<u32>() {
        Ok(seats) => seats,
        Err(_) => {
            let base = page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor)).await;
            let message = base.t.t("admin.invalid_seats");
            return render_detail(
                &ctx,
                &actor,
                &headers,
                form.lang.as_deref(),
                &slug,
                message,
                false,
            )
            .await;
        }
    };
    let Some(period_end) = parse_expiry(Some(&form.period_end)) else {
        let base = page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor)).await;
        let message = base.t.t("admin.invalid_date");
        return render_detail(
            &ctx,
            &actor,
            &headers,
            form.lang.as_deref(),
            &slug,
            message,
            false,
        )
        .await;
    };
    match admin::set_manual_enterprise(&ctx, &actor, &slug, seats, period_end, form.status.trim())
        .await
    {
        Ok(()) => Redirect::to(&format!("/admin/orgs/{slug}?saved=1")).into_response(),
        Err(error) => {
            let base = page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor)).await;
            let message = error_message(&base, &error);
            render_detail(
                &ctx,
                &actor,
                &headers,
                form.lang.as_deref(),
                &slug,
                message,
                false,
            )
            .await
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct TrialForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub trial_end: String,
}

/// `POST /admin/orgs/{slug}/trial`.
pub async fn save_trial(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    auth: AuthContext,
    Form(form): Form<TrialForm>,
) -> Response {
    let actor = match require_admin_actor(auth, &format!("/admin/orgs/{slug}")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let Some(trial_end) = parse_expiry(Some(&form.trial_end)) else {
        let base = page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor)).await;
        let message = base.t.t("admin.invalid_date");
        return render_detail(
            &ctx,
            &actor,
            &headers,
            form.lang.as_deref(),
            &slug,
            message,
            false,
        )
        .await;
    };
    match admin::extend_trial(&ctx, &actor, &slug, trial_end).await {
        Ok(()) => Redirect::to(&format!("/admin/orgs/{slug}?saved=1")).into_response(),
        Err(error) => {
            let base = page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor)).await;
            let message = error_message(&base, &error);
            render_detail(
                &ctx,
                &actor,
                &headers,
                form.lang.as_deref(),
                &slug,
                message,
                false,
            )
            .await
        }
    }
}
