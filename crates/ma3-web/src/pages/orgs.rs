//! Organization pages: create, overview, members, invites, flags, settings.

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use ma3_app::account;
use ma3_app::actor::RequestActor;
use ma3_app::context::AppCtx;
use ma3_app::error::AppError;
use ma3_app::knowledge::{self, Scope, SearchParams};
use ma3_app::org::{self, OrgView};
use ma3_app::usage;
use ma3_core::model::{OrgRole, OrgState};
use serde::Deserialize;

use crate::middleware::AuthContext;

use super::LangQuery;

mod admin;
mod invites;

use super::base::{PageBase, error_message, format_time, is_session, login_redirect, page_base};
pub use admin::{SettingsForm, dismiss_flag, flags_page, hide_flag, save_settings, settings_page};
pub use invites::{AcceptForm, accept_invite, invite_page};

fn status_for(error: &AppError) -> StatusCode {
    match error {
        AppError::NotFound => StatusCode::NOT_FOUND,
        AppError::Forbidden => StatusCode::FORBIDDEN,
        AppError::OrgReadOnly => StatusCode::CONFLICT,
        AppError::Conflict(_) => StatusCode::CONFLICT,
        _ => StatusCode::BAD_REQUEST,
    }
}

#[allow(clippy::result_large_err)]
fn require_session(auth: AuthContext, path: &str) -> Result<RequestActor, Response> {
    match auth.0 {
        Some(actor) if is_session(&actor) => Ok(actor),
        _ => Err(login_redirect(path)),
    }
}

async fn render_error(
    ctx: &AppCtx,
    headers: &HeaderMap,
    lang: Option<&str>,
    actor: &RequestActor,
    error: AppError,
) -> Response {
    let base = page_base(ctx, headers, lang, Some(actor)).await;
    let status = status_for(&error);
    super::base::error_page(base, &error, status)
}

fn state_label(base: &PageBase, state: OrgState) -> String {
    base.t
        .t(&format!("orgs.state.{}", state.as_str()))
        .to_owned()
}

fn state_detail(base: &PageBase, org: &OrgView, now: chrono::DateTime<chrono::Utc>) -> String {
    if org.state != OrgState::Trialing {
        return String::new();
    }
    let days = org
        .trial_ends_at
        .map(|end| (end - now).num_days().max(0))
        .unwrap_or(0);
    base.t
        .format("orgs.trial_ends", &[("days", &days.to_string())])
}

#[derive(Debug, Clone)]
struct OrgRecordView {
    id: String,
    title: String,
    summary: String,
    status_code: String,
    status_label: String,
    author: String,
    created: String,
}

#[derive(Template)]
#[template(path = "orgs_new.html")]
struct NewOrgPage {
    base: PageBase,
    name: String,
    slug: String,
    error: String,
}

#[derive(Debug, Deserialize)]
pub struct NewOrgForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub slug: String,
}

async fn render_new(
    ctx: &AppCtx,
    headers: &HeaderMap,
    lang: Option<&str>,
    actor: &RequestActor,
    name: &str,
    slug: &str,
    error: String,
) -> Response {
    let base = page_base(ctx, headers, lang, Some(actor)).await;
    render_template(&NewOrgPage {
        base,
        name: name.to_owned(),
        slug: slug.to_owned(),
        error,
    })
}

fn render_template<T: Template>(template: &T) -> Response {
    match template.render() {
        Ok(html) => Html(html).into_response(),
        Err(error) => {
            tracing::error!(error = %error, "template render failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "template error").into_response()
        }
    }
}

/// `GET /orgs/new`.
pub async fn new_page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
) -> Response {
    let actor = match require_session(auth, "/orgs/new") {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    render_new(
        &ctx,
        &headers,
        query.lang.as_deref(),
        &actor,
        "",
        "",
        String::new(),
    )
    .await
}

/// `POST /orgs/new`.
pub async fn create(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    auth: AuthContext,
    Form(form): Form<NewOrgForm>,
) -> Response {
    let actor = match require_session(auth, "/orgs/new") {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match org::create_org(&ctx, &actor, &form.name, &form.slug).await {
        Ok(created) => Redirect::to(&format!("/orgs/{}", created.slug)).into_response(),
        Err(error) => {
            let base = page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor)).await;
            let message = error_message(&base, &error);
            render_new(
                &ctx,
                &headers,
                form.lang.as_deref(),
                &actor,
                &form.name,
                &form.slug,
                message,
            )
            .await
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct OverviewQuery {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
}

struct ValueRecordView {
    id: String,
    title: String,
    reuses: i64,
}

struct ValueContributorView {
    public_id: String,
    display_name: String,
    count: i64,
}

struct TeamValueView {
    has_data: bool,
    searches: i64,
    reuse_rate: String,
    reuse_pct: i64,
    hits: i64,
    writes: i64,
    confirmations: i64,
    top_records: Vec<ValueRecordView>,
    contributors: Vec<ValueContributorView>,
}

struct OrgPageView {
    name: String,
    slug: String,
    state_code: String,
    state_label: String,
    state_detail: String,
    is_owner: bool,
    missing_notification_email: bool,
    records: Vec<OrgRecordView>,
    query: String,
    value: TeamValueView,
}

#[derive(Template)]
#[template(path = "org_detail.html")]
struct OrgPage {
    base: PageBase,
    org: OrgPageView,
}

/// `GET /orgs/{slug}`.
pub async fn overview(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<OverviewQuery>,
    Path(slug): Path<String>,
    auth: AuthContext,
) -> Response {
    let actor = match require_session(auth, &format!("/orgs/{slug}")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let lang = query.lang.as_deref();
    let org = match org::get_org(&ctx, &actor, &slug).await {
        Ok(org) => org,
        Err(error) => return render_error(&ctx, &headers, lang, &actor, error).await,
    };
    let base = page_base(&ctx, &headers, lang, Some(&actor)).await;
    let query_text = query.q.as_deref().unwrap_or("").trim().to_owned();
    let records = if query_text.is_empty() {
        match org::recent_records(&ctx, &actor, &slug).await {
            Ok(rows) => rows,
            Err(error) => return render_error(&ctx, &headers, lang, &actor, error).await,
        }
        .into_iter()
        .map(|row| OrgRecordView {
            id: row.id,
            title: row.title,
            summary: row.summary,
            status_code: row.status.clone(),
            status_label: base.t.t(&format!("record.status.{}", row.status)),
            author: row.author,
            created: format_time(Some(row.created_at), ""),
        })
        .collect()
    } else {
        let params = SearchParams {
            query: query_text.clone(),
            scope: Scope::Private,
            space: Some(slug.clone()),
            tags: Vec::new(),
            target_product: None,
            target_component: None,
            limit: 20,
        };
        match knowledge::search(&ctx, &actor, params).await {
            Ok(response) => response
                .results
                .into_iter()
                .map(|hit| OrgRecordView {
                    id: hit.id,
                    title: hit.title,
                    summary: hit.summary,
                    status_code: hit.status.as_str().to_owned(),
                    status_label: base.t.t(&format!("record.status.{}", hit.status.as_str())),
                    author: hit.author,
                    created: format_time(hit.published_at, ""),
                })
                .collect(),
            Err(error) => return render_error(&ctx, &headers, lang, &actor, error).await,
        }
    };
    let value = match usage::team_value(&ctx, &actor, &slug).await {
        Ok(value) => TeamValueView {
            has_data: value.has_data(),
            searches: value.searches,
            reuse_rate: format!("{:.0}%", value.reuse_rate * 100.0),
            reuse_pct: (value.reuse_rate * 100.0).round() as i64,
            hits: value.org_hits,
            writes: value.writes,
            confirmations: value.confirmations,
            top_records: value
                .top_records
                .into_iter()
                .map(|row| ValueRecordView {
                    id: row.id,
                    title: row.title,
                    reuses: row.reuses,
                })
                .collect(),
            contributors: value
                .contributors
                .into_iter()
                .map(|row| ValueContributorView {
                    public_id: row.public_id,
                    display_name: row.display_name,
                    count: row.count,
                })
                .collect(),
        },
        Err(error) => return render_error(&ctx, &headers, lang, &actor, error).await,
    };
    let state_code = org.state.as_str().to_owned();
    let state_label = state_label(&base, org.state);
    let detail = state_detail(&base, &org, ctx.clock.now());
    let is_owner = org.role == Some(OrgRole::Owner);
    let missing_notification_email = is_owner
        && account::details(&ctx, actor.user_id())
            .await
            .map(|details| details.email.as_deref().is_none_or(str::is_empty))
            .unwrap_or(false);
    let view = OrgPageView {
        name: org.name,
        slug: org.slug,
        state_code,
        state_label,
        state_detail: detail,
        is_owner,
        missing_notification_email,
        records,
        query: query_text,
        value,
    };
    render_template(&OrgPage { base, org: view })
}

#[derive(Debug, Clone)]
struct MemberRowView {
    user_id: String,
    public_id: String,
    display_name: String,
    role_code: String,
    role_label: String,
    joined: String,
    records: i64,
    is_self: bool,
}

#[derive(Debug, Clone)]
struct InviteRowView {
    id: String,
    role_label: String,
    uses: i32,
    max_uses: i32,
    expires: String,
    created: String,
    revoked: bool,
}

#[derive(Template)]
#[template(path = "org_members.html")]
struct MembersPage {
    base: PageBase,
    name: String,
    slug: String,
    state_code: String,
    state_label: String,
    is_owner: bool,
    members: Vec<MemberRowView>,
    invites: Vec<InviteRowView>,
    created_url: String,
    error: String,
}

fn role_label(base: &PageBase, role: OrgRole) -> String {
    base.t.t(&format!("orgs.role.{role}")).to_owned()
}

async fn render_members(
    ctx: &AppCtx,
    actor: &RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    slug: &str,
    error: String,
    created_url: String,
) -> Response {
    let org = match org::get_org(ctx, actor, slug).await {
        Ok(org) => org,
        Err(error) => return render_error(ctx, headers, lang, actor, error).await,
    };
    let base = page_base(ctx, headers, lang, Some(actor)).await;
    let state_code = org.state.as_str().to_owned();
    let state_label = state_label(&base, org.state);
    let is_owner = org.role == Some(OrgRole::Owner);
    let members = org::list_members(ctx, actor, slug)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|member| MemberRowView {
            is_self: member.user_id == actor.user_id(),
            user_id: member.user_id,
            public_id: member.public_id,
            display_name: member.display_name,
            role_code: member.role.as_str().to_owned(),
            role_label: role_label(&base, member.role),
            joined: format_time(Some(member.joined_at), ""),
            records: member.records,
        })
        .collect();
    let invites = if is_owner {
        org::list_invites(ctx, actor, slug)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|invite| InviteRowView {
                id: invite.id,
                role_label: role_label(&base, invite.role),
                uses: invite.uses,
                max_uses: invite.max_uses,
                expires: format_time(invite.expires_at, ""),
                created: format_time(Some(invite.created_at), ""),
                revoked: invite.revoked_at.is_some(),
            })
            .collect()
    } else {
        Vec::new()
    };
    render_template(&MembersPage {
        base,
        name: org.name,
        slug: org.slug,
        state_code,
        state_label,
        is_owner,
        members,
        invites,
        created_url,
        error,
    })
}

/// `GET /orgs/{slug}/members`.
pub async fn members(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    Path(slug): Path<String>,
    auth: AuthContext,
) -> Response {
    let actor = match require_session(auth, &format!("/orgs/{slug}/members")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    render_members(
        &ctx,
        &actor,
        &headers,
        query.lang.as_deref(),
        &slug,
        String::new(),
        String::new(),
    )
    .await
}

#[derive(Debug, Deserialize)]
pub struct InviteForm {
    #[serde(default)]
    pub lang: Option<String>,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub max_uses: Option<i32>,
    #[serde(default)]
    pub expires_in_days: Option<i64>,
}

fn parse_role(value: &str) -> Option<OrgRole> {
    value.parse::<OrgRole>().ok()
}

/// `POST /orgs/{slug}/invite`.
pub async fn create_invite(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    auth: AuthContext,
    Form(form): Form<InviteForm>,
) -> Response {
    let actor = match require_session(auth, &format!("/orgs/{slug}/members")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let role = parse_role(&form.role).unwrap_or(OrgRole::Member);
    match org::create_invite(
        &ctx,
        &actor,
        &slug,
        role,
        form.max_uses.unwrap_or(1),
        form.expires_in_days,
    )
    .await
    {
        Ok(created) => {
            render_members(
                &ctx,
                &actor,
                &headers,
                form.lang.as_deref(),
                &slug,
                String::new(),
                created.url,
            )
            .await
        }
        Err(error) => {
            let base = page_base(&ctx, &headers, form.lang.as_deref(), Some(&actor)).await;
            let message = error_message(&base, &error);
            render_members(
                &ctx,
                &actor,
                &headers,
                form.lang.as_deref(),
                &slug,
                message,
                String::new(),
            )
            .await
        }
    }
}

/// `POST /orgs/{slug}/invites/{invite_id}/revoke`.
pub async fn revoke_invite(
    State(ctx): State<AppCtx>,
    Path((slug, invite_id)): Path<(String, String)>,
    auth: AuthContext,
) -> Response {
    let actor = match require_session(auth, &format!("/orgs/{slug}/members")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match org::revoke_invite(&ctx, &actor, &slug, &invite_id).await {
        Ok(()) => Redirect::to(&format!("/orgs/{slug}/members")).into_response(),
        Err(error) => render_error(&ctx, &HeaderMap::new(), None, &actor, error).await,
    }
}

#[derive(Debug, Deserialize)]
pub struct RoleForm {
    #[serde(default)]
    pub role: String,
}

/// `POST /orgs/{slug}/members/{user_id}/role`.
pub async fn change_role(
    State(ctx): State<AppCtx>,
    Path((slug, user_id)): Path<(String, String)>,
    auth: AuthContext,
    Form(form): Form<RoleForm>,
) -> Response {
    let actor = match require_session(auth, &format!("/orgs/{slug}/members")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let Some(role) = parse_role(&form.role) else {
        let error = AppError::Validation(vec![ma3_core::validate::FieldError::new(
            "role",
            "must be owner or member",
        )]);
        return render_error(&ctx, &HeaderMap::new(), None, &actor, error).await;
    };
    match org::change_role(&ctx, &actor, &slug, &user_id, role).await {
        Ok(()) => Redirect::to(&format!("/orgs/{slug}/members")).into_response(),
        Err(error) => render_error(&ctx, &HeaderMap::new(), None, &actor, error).await,
    }
}

/// `POST /orgs/{slug}/members/{user_id}/remove`.
pub async fn remove_member(
    State(ctx): State<AppCtx>,
    Path((slug, user_id)): Path<(String, String)>,
    auth: AuthContext,
) -> Response {
    let actor = match require_session(auth, &format!("/orgs/{slug}/members")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match org::remove_member(&ctx, &actor, &slug, &user_id).await {
        Ok(()) => Redirect::to(&format!("/orgs/{slug}/members")).into_response(),
        Err(error) => render_error(&ctx, &HeaderMap::new(), None, &actor, error).await,
    }
}

/// `POST /orgs/{slug}/leave`.
pub async fn leave(
    State(ctx): State<AppCtx>,
    Path(slug): Path<String>,
    auth: AuthContext,
) -> Response {
    let actor = match require_session(auth, &format!("/orgs/{slug}/members")) {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    match org::leave_org(&ctx, &actor, &slug).await {
        Ok(()) => Redirect::to("/").into_response(),
        Err(error) => render_error(&ctx, &HeaderMap::new(), None, &actor, error).await,
    }
}
