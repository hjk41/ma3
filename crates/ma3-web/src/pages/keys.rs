//! API key management and authorized OAuth applications.

use askama::Template;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use ma3_app::actor::RequestActor;
use ma3_app::context::AppCtx;
use ma3_app::{account, spaces};
use ma3_core::model::SpaceKind;

use crate::middleware::AuthContext;

use super::LangQuery;
use super::base::{
    PageBase, error_message, form_value, form_values, format_time, is_session, login_redirect,
    page_base, parse_expiry, parse_form,
};

#[derive(Debug, Clone)]
struct SpaceOption {
    id: String,
    label: String,
    checked: bool,
}

#[derive(Debug, Clone)]
struct KeyItem {
    id: String,
    name: String,
    prefix: String,
    created: String,
    last_used: String,
    last_revealed: String,
    read_only: bool,
    spaces_label: String,
    expires_label: String,
    expiry_date: String,
    edit_spaces: Vec<SpaceOption>,
}

#[derive(Debug, Clone)]
struct GrantItem {
    id: String,
    client: String,
    scope: String,
    created: String,
    last_used: String,
    revoked: bool,
}

#[derive(Template)]
#[template(path = "keys.html")]
struct KeysPage {
    base: PageBase,
    keys: Vec<KeyItem>,
    spaces: Vec<SpaceOption>,
    grants: Vec<GrantItem>,
    created_plaintext: String,
    revealed_plaintext: String,
    error: String,
}

#[derive(Template)]
#[template(path = "reveal.html")]
struct RevealFragment {
    t: super::i18n::I18n,
    plaintext: String,
}

#[derive(Template)]
#[template(path = "error_fragment.html")]
struct ErrorFragment {
    message: String,
}

fn space_label(base: &PageBase, space: &spaces::ResolvedSpace) -> String {
    match space.ctx.kind {
        SpaceKind::Commons => base.t.t("keys.commons").to_owned(),
        SpaceKind::Personal => base.t.t("keys.personal").to_owned(),
        SpaceKind::Org => space.display_name.clone(),
    }
}

fn is_checked(space: &spaces::ResolvedSpace, selected: Option<&[String]>) -> bool {
    selected.is_some_and(|ids| ids.iter().any(|id| id.as_str() == space.ctx.id.as_str()))
}

fn space_options(
    base: &PageBase,
    spaces: &[spaces::ResolvedSpace],
    selected: Option<&[String]>,
) -> Vec<SpaceOption> {
    spaces
        .iter()
        .map(|space| SpaceOption {
            id: space.ctx.id.to_string(),
            label: space_label(base, space),
            checked: is_checked(space, selected),
        })
        .collect()
}

async fn render_page(
    ctx: &AppCtx,
    actor: &RequestActor,
    headers: &HeaderMap,
    lang: Option<&str>,
    created_plaintext: String,
    revealed_plaintext: String,
    error: String,
) -> Response {
    let base = page_base(ctx, headers, lang, Some(actor)).await;
    let keys = match account::list_keys(ctx, actor.user_id()).await {
        Ok(keys) => keys,
        Err(error) => {
            return super::base::error_page(base, &error, StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let readable = match spaces::readable_spaces(ctx, actor).await {
        Ok(spaces) => spaces,
        Err(error) => {
            return super::base::error_page(base, &error, StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let grants = match account::list_grants(ctx, actor.user_id()).await {
        Ok(grants) => grants,
        Err(error) => {
            return super::base::error_page(base, &error, StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    let key_items = keys
        .into_iter()
        .map(|key| {
            let edit_spaces = space_options(&base, &readable, key.space_ids.as_deref());
            let spaces_label = match key.space_ids.as_deref() {
                None => base.t.t("keys.all_spaces").to_owned(),
                Some(ids) => {
                    let labels: Vec<String> = readable
                        .iter()
                        .filter(|space| ids.iter().any(|id| id.as_str() == space.ctx.id.as_str()))
                        .map(|space| space_label(&base, space))
                        .collect();
                    if labels.is_empty() {
                        ids.join(", ")
                    } else {
                        labels.join(", ")
                    }
                }
            };
            KeyItem {
                id: key.id,
                name: if key.name.is_empty() {
                    base.t.t("common.none").to_owned()
                } else {
                    key.name
                },
                prefix: key.prefix,
                created: format_time(Some(key.created_at), ""),
                last_used: format_time(key.last_used_at, &base.t.t("common.never")),
                last_revealed: format_time(key.last_revealed_at, &base.t.t("common.never")),
                read_only: key.read_only,
                spaces_label,
                expires_label: format_time(key.expires_at, &base.t.t("keys.never_expires")),
                expiry_date: key
                    .expires_at
                    .map(|value| value.format("%Y-%m-%d").to_string())
                    .unwrap_or_default(),
                edit_spaces,
            }
        })
        .collect();

    let grant_items = grants
        .into_iter()
        .map(|grant| GrantItem {
            id: grant.id,
            client: grant
                .client_name
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(grant.client_id),
            scope: grant.scope,
            created: format_time(Some(grant.created_at), ""),
            last_used: format_time(grant.last_used_at, &base.t.t("common.never")),
            revoked: grant.revoked_at.is_some(),
        })
        .collect();

    let template = KeysPage {
        spaces: space_options(&base, &readable, None),
        base,
        keys: key_items,
        grants: grant_items,
        created_plaintext,
        revealed_plaintext,
        error,
    };
    match template.render() {
        Ok(html) => Html(html).into_response(),
        Err(error) => {
            tracing::error!(error = %error, "keys template render failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "template error").into_response()
        }
    }
}

#[allow(clippy::result_large_err)]
fn session_actor(auth: AuthContext) -> Result<RequestActor, Response> {
    match auth.0 {
        Some(actor) if is_session(&actor) => Ok(actor),
        _ => Err(login_redirect("/settings/keys")),
    }
}

fn is_htmx(headers: &HeaderMap) -> bool {
    headers.contains_key("HX-Request")
}

fn fragment<T: Template>(template: &T) -> Response {
    match template.render() {
        Ok(html) => Html(html).into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "template error").into_response(),
    }
}

/// `GET /settings/keys`.
pub async fn page(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
) -> Response {
    let Ok(actor) = session_actor(auth) else {
        return login_redirect("/settings/keys");
    };
    render_page(
        &ctx,
        &actor,
        &headers,
        query.lang.as_deref(),
        String::new(),
        String::new(),
        String::new(),
    )
    .await
}

/// `POST /settings/keys`.
pub async fn create(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    auth: AuthContext,
    body: Bytes,
) -> Response {
    let Ok(actor) = session_actor(auth) else {
        return login_redirect("/settings/keys");
    };
    let form = parse_form(&body);
    let lang = form_value(&form, "lang").or(query.lang.as_deref());
    let name = form_value(&form, "name").unwrap_or_default();
    let read_only = form_value(&form, "read_only").is_some();
    let selected: Vec<String> = form_values(&form, "space_ids")
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();
    let space_ids = (!selected.is_empty()).then_some(selected);
    let expires_at = parse_expiry(form_value(&form, "expiry"));

    match account::create_key(&ctx, &actor, name, read_only, space_ids, expires_at).await {
        Ok(created) => {
            render_page(
                &ctx,
                &actor,
                &headers,
                lang,
                created.plaintext,
                String::new(),
                String::new(),
            )
            .await
        }
        Err(error) => {
            let base = page_base(&ctx, &headers, lang, Some(&actor)).await;
            let message = error_message(&base, &error);
            render_page(
                &ctx,
                &actor,
                &headers,
                lang,
                String::new(),
                String::new(),
                message,
            )
            .await
        }
    }
}

/// `POST /settings/keys/{id}/reveal`.
pub async fn reveal(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    Path(id): Path<String>,
    auth: AuthContext,
) -> Response {
    let Ok(actor) = session_actor(auth) else {
        return login_redirect("/settings/keys");
    };
    match account::reveal_key(&ctx, &actor, &id).await {
        Ok(plaintext) if is_htmx(&headers) => {
            let base = page_base(&ctx, &headers, query.lang.as_deref(), Some(&actor)).await;
            fragment(&RevealFragment {
                t: base.t,
                plaintext,
            })
        }
        Ok(plaintext) => {
            render_page(
                &ctx,
                &actor,
                &headers,
                query.lang.as_deref(),
                String::new(),
                plaintext,
                String::new(),
            )
            .await
        }
        Err(error) if is_htmx(&headers) => {
            let base = page_base(&ctx, &headers, query.lang.as_deref(), Some(&actor)).await;
            let message = error_message(&base, &error);
            let mut response = fragment(&ErrorFragment { message });
            response.headers_mut().insert(
                "HX-Retarget",
                header::HeaderValue::from_str(&format!("#reveal-{id}"))
                    .unwrap_or_else(|_| header::HeaderValue::from_static("#record-error")),
            );
            response
        }
        Err(error) => {
            let base = page_base(&ctx, &headers, query.lang.as_deref(), Some(&actor)).await;
            let message = error_message(&base, &error);
            render_page(
                &ctx,
                &actor,
                &headers,
                query.lang.as_deref(),
                String::new(),
                String::new(),
                message,
            )
            .await
        }
    }
}

/// `POST /settings/keys/{id}/edit`.
pub async fn edit(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    Path(id): Path<String>,
    auth: AuthContext,
    body: Bytes,
) -> Response {
    let Ok(actor) = session_actor(auth) else {
        return login_redirect("/settings/keys");
    };
    let form = parse_form(&body);
    let lang = form_value(&form, "lang").or(query.lang.as_deref());
    let name = form_value(&form, "name").unwrap_or_default();
    let read_only = form_value(&form, "read_only").is_some();
    let selected: Vec<String> = form_values(&form, "space_ids")
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();
    let space_ids = (!selected.is_empty()).then_some(selected);
    let expires_at = parse_expiry(form_value(&form, "expiry"));

    match account::update_key(&ctx, &actor, &id, name, read_only, space_ids, expires_at).await {
        Ok(_) => Redirect::to("/settings/keys").into_response(),
        Err(error) => {
            let base = page_base(&ctx, &headers, lang, Some(&actor)).await;
            let message = error_message(&base, &error);
            render_page(
                &ctx,
                &actor,
                &headers,
                lang,
                String::new(),
                String::new(),
                message,
            )
            .await
        }
    }
}

/// `POST /settings/keys/{id}/delete`.
pub async fn delete(
    State(ctx): State<AppCtx>,
    headers: HeaderMap,
    Query(query): Query<LangQuery>,
    Path(id): Path<String>,
    auth: AuthContext,
) -> Response {
    let Ok(actor) = session_actor(auth) else {
        return login_redirect("/settings/keys");
    };
    match account::delete_key(&ctx, &actor, &id).await {
        Ok(()) => Redirect::to("/settings/keys").into_response(),
        Err(error) => {
            let base = page_base(&ctx, &headers, query.lang.as_deref(), Some(&actor)).await;
            let message = error_message(&base, &error);
            render_page(
                &ctx,
                &actor,
                &headers,
                query.lang.as_deref(),
                String::new(),
                String::new(),
                message,
            )
            .await
        }
    }
}

/// `POST /settings/grants/{id}/revoke`.
pub async fn revoke(
    State(ctx): State<AppCtx>,
    auth: AuthContext,
    Path(id): Path<String>,
) -> Response {
    let Ok(actor) = session_actor(auth) else {
        return login_redirect("/settings/keys");
    };
    let _ = account::revoke_grant(&ctx, actor.user_id(), &id).await;
    Redirect::to("/settings/keys").into_response()
}
