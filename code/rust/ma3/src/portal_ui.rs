//! Port of the legacy server-rendered user portal.
use crate::auth::{self, Actor};
use crate::repo;
use crate::server::{ApiError, AppState};
use crate::ui::{self, escape as esc, Page};
use axum::{
    extract::{Form, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::HashMap;

fn redirect(location: &str) -> Response {
    crate::server::redirect_status(location, StatusCode::FOUND)
}

fn redirect303(location: &str) -> Response {
    crate::server::redirect_status(location, StatusCode::SEE_OTHER)
}

async fn needs_owner(state: &AppState) -> bool {
    state.config.local_auth_enabled()
        && repo::count_local_accounts(&state.db).await.unwrap_or(0) == 0
}

async fn actor(state: &AppState, headers: &HeaderMap) -> Result<Actor, ApiError> {
    auth::resolve_actor(&state.config, &state.db, headers)
        .await
        .map_err(ApiError::from)
}

async fn readable_record(state: &AppState, user: &Actor, record_id: &str) -> Result<Value, ApiError> {
    let row = sqlx::query(&state.db.sql(
        "SELECT id,library_id,case_id,status,problem,outcome,result_summary,created_at,created_by
         FROM records WHERE id=?",
    ))
    .bind(record_id)
    .fetch_optional(&state.db.pool)
    .await?
    .ok_or_else(|| ApiError::not_found("record not found"))?;
    let library_id: String = row.try_get("library_id")?;
    let status: String = row.try_get("status")?;
    let created_by: Option<String> = row.try_get("created_by").ok().flatten();
    let owner = created_by.as_deref() == Some(user.principal_id.as_str());
    let public = sqlx::query_scalar::<_, String>(&state.db.sql(
        "SELECT visibility FROM libraries WHERE id=?",
    ))
    .bind(&library_id)
    .fetch_optional(&state.db.pool)
    .await?
    .as_deref()
        == Some("public");
    if !owner && !user.is_admin && !user.readable.contains(&library_id) && !public {
        return Err(ApiError::not_found("record not found"));
    }
    if status != "active" && !owner && !user.is_admin {
        return Err(ApiError::not_found("record not found"));
    }
    Ok(json!({
        "id": row.try_get::<String,_>("id").unwrap_or_default(),
        "library_id": library_id,
        "case_id": row.try_get::<Option<String>,_>("case_id").ok().flatten(),
        "status": status,
        "problem": row.try_get::<String,_>("problem").unwrap_or_default(),
        "outcome": row.try_get::<String,_>("outcome").unwrap_or_default(),
        "result_summary": row.try_get::<String,_>("result_summary").unwrap_or_default(),
        "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
        "created_by": created_by,
    }))
}

async fn record_payload_value(state: &AppState, record_id: &str) -> Result<Value, ApiError> {
    let column = if state.config.database_backend() == "postgresql" {
        "payload_json::text"
    } else {
        "payload_json"
    };
    let raw: Option<String> = sqlx::query_scalar(&state.db.sql(&format!(
        "SELECT {column} FROM records WHERE id=?"
    )))
    .bind(record_id)
    .fetch_optional(&state.db.pool)
    .await?
    .flatten();
    Ok(raw
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_else(|| json!({})))
}

fn login_redirect(next: &str) -> Response {
    redirect(&format!("/auth/login?next={next}"))
}

fn locale(headers: &HeaderMap, query: &HashMap<String, String>) -> String {
    ui::resolve_locale(headers, query)
}

fn t(locale: &str, key: &str) -> String {
    ui::tr(locale, key, &[])
}

pub(crate) fn oidc_required_response(
    state: &AppState,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> Result<Response, ApiError> {
    let locale = locale(headers, query);
    let base = ui::base_url(state, headers);
    let bootstrap = state.config.bootstrap_selfhost;
    let title_key = if bootstrap {
        "portal.oidc_required.bootstrap_title"
    } else {
        "portal.oidc_required.title"
    };
    let body_key = if bootstrap {
        "portal.oidc_required.bootstrap_body"
    } else {
        "portal.oidc_required.body"
    };
    let primary_href = if bootstrap {
        format!("{base}/mcp/info")
    } else {
        format!("{base}/ui/home/")
    };
    let primary_label = if bootstrap {
        t(&locale, "portal.oidc_required.cta_mcp")
    } else {
        t(&locale, "portal.oidc_required.cta_home")
    };
    let docs_href = format!("{base}/client/agent-onboarding.md");
    let body = format!(
        r#"
  <div class="page-403">
    <h1>{}</h1>
    <p>{}</p>
    <p>
      <a class="btn primary" href="{}">{}</a>
      <a class="btn subtle" href="{}">{}</a>
      <a class="btn" href="{base}/ui/home/">{}</a>
    </p>
  </div>"#,
        esc(&t(&locale, title_key)),
        esc(&t(&locale, body_key)),
        esc(&primary_href),
        esc(&primary_label),
        esc(&docs_href),
        esc(&t(&locale, "portal.oidc_required.cta_docs")),
        esc(&t(&locale, "portal.oidc_required.cta_home")),
    );
    let page = Page::new(t(&locale, title_key), body)
        .minimal()
        .brand(format!("{base}/ui/home/"))
        .status(StatusCode::SERVICE_UNAVAILABLE);
    ui::render(state, headers, query, page)
}

// ------------------------------------------------------------------ landing

pub async fn home(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let locale = locale(&headers, &query);
    let user = actor(&state, &headers).await?;
    if !needs_owner(&state).await && user.is_authenticated() {
        return Ok(redirect("/ui/me/"));
    }
    let base = ui::base_url(&state, &headers);
    let lib_id = crate::schema::DEFAULT_LIBRARY_ID;
    let stats = repo::library_stats(&state.db, lib_id).await?.unwrap_or_else(|| json!({}));
    let cases = stats["cases"].as_i64().unwrap_or(0);
    let records = stats["records"]["total"].as_i64().unwrap_or(0);
    let active = stats["records"]["by_status"]["active"].as_i64().unwrap_or(0);
    let setup_needed = needs_owner(&state).await;
    let registration_open = repo::is_registration_open(&state.db, &state.config).await.unwrap_or(true);
    let primary_href = if setup_needed {
        format!("{base}/ui/setup/")
    } else if state.config.portal_auth_enabled() {
        format!("{base}/auth/login?next={base}/ui/me/")
    } else if state.config.bootstrap_selfhost {
        format!("{base}/mcp/info")
    } else {
        format!("{base}/client/agent-onboarding.md")
    };
    let primary_label = if setup_needed {
        t(&locale, "setup.admin_title")
    } else if state.config.local_auth_enabled() && !registration_open {
        t(&locale, "landing.hero.cta_signin")
    } else if state.config.portal_auth_enabled() {
        t(&locale, "landing.hero.cta_primary")
    } else if state.config.bootstrap_selfhost {
        t(&locale, "landing.hero.cta_primary_bootstrap")
    } else {
        t(&locale, "landing.hero.cta_primary_dev")
    };
    let library_href = format!("{base}/ui/libraries/{lib_id}/");
    let docs_href = format!("{base}/client/agent-onboarding.md");
    let connect_href = format!("{base}/client/connect.md");
    let paste_prompt = ui::tr(&locale, "landing.connect_prompt", &[("base", &base)]);
    let local_alert = if state.config.local_auth_enabled() {
        let key = if registration_open { "landing.local_auth_alert" } else { "landing.local_auth_alert_closed" };
        format!(r#"<div class="alert info">{}</div>"#, esc(&t(&locale, key)))
    } else if !state.config.oidc_configured() {
        let key = if state.config.bootstrap_selfhost { "landing.bootstrap_alert" } else { "landing.dev_alert" };
        format!(r#"<div class="alert info">{}</div>"#, esc(&t(&locale, key)))
    } else {
        String::new()
    };
    let workflow = (1..=5).map(|i| format!(
        r#"<li><span class="landing-flow-step">{i}</span><span class="landing-flow-text">{}</span></li>"#,
        esc(&t(&locale, &format!("landing.workflow.s{i}")))
    )).collect::<String>();
    let features = (1..=3).map(|i| format!(
        r#"<div class="card landing-feature-card"><div class="card-body"><h3>{}</h3><p>{}</p></div></div>"#,
        esc(&t(&locale, &format!("landing.features.f{i}_title"))),
        esc(&t(&locale, &format!("landing.features.f{i}_body")))
    )).collect::<String>();
    let mut getstarted = String::new();
    if state.config.local_auth_enabled() {
        let prefix = if setup_needed {
            "landing.getstarted.local"
        } else if !registration_open
            || repo::setup_complete(&state.db, &state.config)
                .await
                .unwrap_or(false)
        {
            "landing.getstarted.local_ready"
        } else {
            "landing.getstarted.local_ramp"
        };
        for i in 1..=4 {
            getstarted.push_str(&format!(
                "<li>{}</li>",
                esc(&t(&locale, &format!("{prefix}.s{i}")))
            ));
        }
    } else {
        getstarted.push_str(&format!(
            "<li>{}</li><li>{}</li><li>{}<a href=\"{}\">{}</a>{}</li><li>{}</li>",
            esc(&t(&locale, "landing.getstarted.s1")),
            esc(&t(&locale, "landing.getstarted.s2")),
            esc(&t(&locale, "landing.getstarted.s3_prefix")),
            esc(&docs_href),
            esc(&t(&locale, "landing.getstarted.s3_link")),
            esc(&t(&locale, "landing.getstarted.s3_suffix")),
            esc(&t(&locale, "landing.getstarted.s4")),
        ));
    }
    let cards = ui::stat_cards(&[
        (t(&locale, "landing.status.cases"), cases.to_string(), None),
        (t(&locale, "landing.status.records"), records.to_string(), None),
        (t(&locale, "landing.status.active"), active.to_string(), None),
        (t(&locale, "landing.status.version"), state.config.service_version.clone(), None),
    ]);
    let body = format!(r#"
<div class="landing-hero">
  <h1 class="landing-hero-title">{title}</h1>
  <p class="landing-hero-lead">{subtitle}</p>
  <div class="landing-hero-actions">
    <a class="btn primary" href="{primary_href}">{primary_label}</a>
    <a class="btn" href="{library_href}">{cta_library}</a>
    <a class="btn subtle" href="{docs_href}">{cta_docs}</a>
    <a class="btn subtle" href="/auth/login?next=/ui/me/">{cta_signin}</a>
  </div>
</div>
{local_alert}
<section class="landing-section"><h2 class="landing-section-title">{problem_title}</h2><ul class="landing-problem-list">
<li>{p1}</li><li>{p2}</li><li>{p3}</li></ul></section>
<section class="landing-section"><h2 class="landing-section-title">{product_title}</h2>
<div class="landing-compare-grid"><div class="card"><div class="card-body"><h3>{is_title}</h3><ul><li>{is1}</li><li>{is2}</li><li>{is3}</li></ul></div></div>
<div class="card"><div class="card-body"><h3>{isnot_title}</h3><ul><li>{isnot1}</li><li>{isnot2}</li><li>{isnot3}</li></ul></div></div></div></section>
<section class="landing-section"><h2 class="landing-section-title">{workflow_title}</h2><ol class="landing-flow">{workflow}</ol></section>
<section class="landing-section"><h2 class="landing-section-title">{features_title}</h2><div class="landing-feature-grid">{features}</div></section>
<section class="landing-section landing-status"><h2 class="landing-section-title">{status_title}</h2>{cards}
<p class="landing-status-meta">{status_meta}</p><p style="margin-top:12px;"><a class="btn subtle" href="{library_href}">{view_library}</a></p></section>
<section class="landing-section landing-getstarted"><h2 class="landing-section-title">{getstarted_title}</h2><ol class="landing-numbered-steps">{getstarted}</ol>
<div class="landing-getstarted-cta"><a class="btn primary" href="{primary_href}">{primary_label}</a></div></section>
<section class="landing-section"><h2 class="landing-section-title">{connect_title}</h2><p class="card-muted">{connect_intro}</p>
<textarea class="hero-key" readonly rows="4" onclick="this.select()">{paste}</textarea>
<p style="margin-top:12px;"><a class="btn" href="{connect_href}">{connect_docs}</a> <a class="btn subtle" href="{docs_href}">{cta_docs}</a></p></section>
<section class="landing-section"><h2 class="landing-section-title">{community_title}</h2><p class="landing-section-lead">{community_lead}</p>
<p style="margin-top:12px;"><a class="btn" href="https://ma3-talk.slack.com">{community_cta}</a></p></section>
"#,
        title=esc(&t(&locale,"landing.hero.title")), subtitle=esc(&t(&locale,"landing.hero.subtitle")),
        primary_href=esc(&primary_href), primary_label=esc(&primary_label),
        library_href=esc(&library_href), cta_library=esc(&t(&locale,"landing.hero.cta_library")),
        docs_href=esc(&docs_href), cta_docs=esc(&t(&locale,"landing.hero.cta_docs")),
        cta_signin=esc(&t(&locale,"landing.hero.cta_primary")),
        local_alert=local_alert,
        problem_title=esc(&t(&locale,"landing.problem.title")),
        p1=esc(&t(&locale,"landing.problem.b1")),p2=esc(&t(&locale,"landing.problem.b2")),p3=esc(&t(&locale,"landing.problem.b3")),
        product_title=esc(&t(&locale,"landing.product.title")),
        is_title=esc(&t(&locale,"landing.product.is_title")),is1=esc(&t(&locale,"landing.product.is_b1")),is2=esc(&t(&locale,"landing.product.is_b2")),is3=esc(&t(&locale,"landing.product.is_b3")),
        isnot_title=esc(&t(&locale,"landing.product.isnot_title")),isnot1=esc(&t(&locale,"landing.product.isnot_b1")),isnot2=esc(&t(&locale,"landing.product.isnot_b2")),isnot3=esc(&t(&locale,"landing.product.isnot_b3")),
        workflow_title=esc(&t(&locale,"landing.workflow.title")),workflow=workflow,
        features_title=esc(&t(&locale,"landing.features.title")),features=features,
        status_title=esc(&t(&locale,"landing.status.title")),cards=cards,
        status_meta=esc(&ui::tr(&locale,"landing.status.meta",&[
            ("instance", state.config.instance_id.as_deref().unwrap_or("local")),
            ("running",&t(&locale,"landing.status.running")),
            ("version",&state.config.service_version),
        ])),
        view_library=esc(&t(&locale,"landing.status.view_library")),
        getstarted_title=esc(&t(&locale,"landing.getstarted.title")),getstarted=getstarted,
        connect_title=esc(&t(&locale,"landing.connect_title")),connect_intro=esc(&t(&locale,"landing.connect_intro")),
        paste=esc(&paste_prompt), connect_href=esc(&connect_href), connect_docs=esc(&t(&locale,"landing.connect_docs")),
        community_title=esc(&t(&locale,"landing.community.title")),community_lead=esc(&t(&locale,"landing.community.lead")),community_cta=esc(&t(&locale,"landing.community.cta")),
    );
    let page = Page::new(t(&locale, "landing.meta.title"), body)
        .minimal()
        .brand(format!("{base}/ui/home/"))
        .description(t(&locale, "landing.meta.description"));
    Ok(ui::render(&state, &headers, &query, page)?)
}

pub async fn root(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    if needs_owner(&state).await {
        return Ok(redirect("/ui/setup/"));
    }
    let user = actor(&state, &headers).await?;
    Ok(redirect(if user.is_authenticated() { "/ui/me/" } else { "/ui/home/" }))
}

// ----------------------------------------------------------------------- me

pub async fn me(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    if !state.config.portal_auth_enabled() {
        return oidc_required_response(&state, &headers, &query);
    }
    if needs_owner(&state).await {
        return Ok(redirect("/ui/setup/"));
    }
    let user = actor(&state, &headers).await?;
    if !user.is_authenticated() {
        return Ok(login_redirect("/ui/me/"));
    }
    if !repo::display_name_locked(&state.db, &user.principal_id)
        .await
        .unwrap_or(false)
    {
        return Ok(redirect("/ui/me/setup/?next=/ui/me/"));
    }
    let locale = locale(&headers, &query);
    let base = ui::base_url(&state, &headers);
    repo::ensure_personal_org(&state.db, &user.principal_id, &user.display_name).await?;
    let writes: i64 = sqlx::query_scalar(&state.db.sql(
        "SELECT COUNT(*) FROM write_audit_log WHERE principal_id=?",
    )).bind(&user.principal_id).fetch_one(&state.db.pool).await.unwrap_or(0);
    let buffered: i64 = sqlx::query_scalar(&state.db.sql(
        "SELECT COUNT(*) FROM records WHERE created_by=? AND status='buffered'",
    )).bind(&user.principal_id).fetch_one(&state.db.pool).await.unwrap_or(0);
    let votes: i64 = sqlx::query_scalar(&state.db.sql(
        "SELECT COUNT(*) FROM record_feedback WHERE principal_id=?",
    )).bind(&user.principal_id).fetch_one(&state.db.pool).await.unwrap_or(0);
    let libraries = repo::list_libraries(&state.db, &user.principal_id).await?;
    let orgs: i64 = sqlx::query_scalar(&state.db.sql(
        "SELECT COUNT(*) FROM org_members WHERE principal_id=? AND seat_status='active'",
    )).bind(&user.principal_id).fetch_one(&state.db.pool).await.unwrap_or(0);
    let keys = repo::list_api_keys(&state.db, &state.config, &user.principal_id).await?;
    let recent = sqlx::query(&state.db.sql(
        "SELECT w.record_id,w.created_at,w.report_kind,l.name AS library_name,r.status,r.problem,
                CASE WHEN rd.record_id IS NOT NULL THEN 1 ELSE 0 END AS is_deleted
         FROM write_audit_log w LEFT JOIN libraries l ON l.id=w.library_id
         LEFT JOIN records r ON r.id=w.record_id LEFT JOIN record_deletions rd ON rd.record_id=w.record_id
         WHERE w.principal_id=? ORDER BY w.created_at DESC LIMIT 5",
    )).bind(&user.principal_id).fetch_all(&state.db.pool).await?;
    let lib_rows = libraries.iter().take(5).map(|lib| {
        let lid = lib["library_id"].as_str().unwrap_or_default();
        let owner = lib["owner_principal_id"].as_str() == Some(user.principal_id.as_str());
        let writable = user.is_admin || user.writable.contains(lid);
        let maintainer = user.is_admin || user.maintainer.contains(lid) || owner;
        let role = if owner { "owner" } else if maintainer { "maintainer" } else if writable { "writer" } else { "reader" };
        let access = if user.is_admin { "admin" } else if writable { "write" } else { "read" };
        vec![
            format!(r#"<a class="key-link" href="{base}/ui/libraries/{lid}/">{}</a>"#, esc(lib["name"].as_str().unwrap_or_default())),
            ui::badge(lib["visibility"].as_str().unwrap_or(""), "muted"),
            esc(access), esc(role),
        ]
    }).collect::<Vec<_>>();
    let mut recent_items = String::new();
    for row in recent {
        let rid: Option<String> = row.try_get("record_id").ok();
        let deleted: i64 = row.try_get("is_deleted").unwrap_or(0);
        let problem = row.try_get::<Option<String>, _>("problem").ok().flatten().unwrap_or_default();
        if rid.is_none() || deleted != 0 {
            recent_items.push_str(&format!(r#"<div class="list-item"><div class="list-item-title">{}</div><div class="list-item-meta">{} · {}</div></div>"#,
                esc(&problem.chars().take(60).collect::<String>()), esc(&row.try_get::<Option<String>,_>("library_name").ok().flatten().unwrap_or_default()), esc(&t(&locale,"portal.me.deleted_suffix"))));
        } else {
            recent_items.push_str(&format!(r#"<a class="list-item" href="{base}/ui/records/{}/"><div class="list-item-title">{}</div><div class="list-item-meta">{} · {}</div></a>"#,
                esc(rid.as_deref().unwrap_or_default()), esc(&problem.chars().take(60).collect::<String>()),
                esc(&row.try_get::<Option<String>,_>("library_name").ok().flatten().unwrap_or_default()),
                esc(&row.try_get::<String,_>("created_at").unwrap_or_default())));
        }
    }
    if recent_items.is_empty() {
        recent_items = format!(r#"<div class="empty"><div class="empty-icon">⬡</div><div>{}</div><div class="empty-cta"><a class="btn primary" href="{base}/ui/keys/">{}</a> <a class="btn" href="{base}/client/connect.md">{}</a></div></div>"#,
            esc(&t(&locale,"portal.me.no_contributions")), esc(&t(&locale,"portal.me.create_key")), esc(&t(&locale,"portal.me.connect_short_docs")));
    }
    let cards = ui::stat_cards(&[
        (t(&locale,"portal.me.stats.records"), writes.to_string(), Some(format!("{base}/ui/me/writes/"))),
        (t(&locale,"portal.me.stats.buffered"), buffered.to_string(), Some(format!("{base}/ui/me/writes/?status=buffered"))),
        (t(&locale,"portal.me.stats.libraries"), libraries.len().to_string(), Some(format!("{base}/ui/libraries/"))),
        (t(&locale,"portal.me.stats.orgs"), orgs.to_string(), Some(format!("{base}/ui/orgs/"))),
        (t(&locale,"portal.me.stats.votes"), votes.to_string(), Some(format!("{base}/ui/me/votes/"))),
        (t(&locale,"portal.me.stats.keys"), keys.len().to_string(), Some(format!("{base}/ui/keys/"))),
    ]);
    let setup_banner = if repo::setup_complete(&state.db, &state.config).await.unwrap_or(true) { String::new() } else {
        format!(r#"<div class="alert info"><a href="/ui/setup/">{}</a></div>"#, esc(&t(&locale,"setup.banner_admin")))
    };
    let body = format!(r#"
{setup_banner}
<div class="profile-header"><div class="profile-avatar">{}</div><div><h2 class="profile-name">{}</h2><div class="profile-meta">{}</div></div></div>
<nav class="subnav-links"><a href="{base}/ui/me/" class="active">{}</a><a href="{base}/ui/me/settings/">{}</a></nav>
<div class="card"><div class="card-header"><h2>{}</h2></div><div class="card-body">
<p class="card-muted">{}</p>
<textarea class="hero-key" readonly rows="7" cols="100" style="width:100%;min-height:150px;white-space:pre-wrap;" onclick="this.select()">{}</textarea>
<p style="margin-top:10px;"><a class="btn" href="{base}/client/connect.md">{}</a> <a class="btn subtle" href="{base}/client/agent-onboarding.md">{}</a></p>
</div></div>
{cards}
<div class="card" style="margin-top:16px;"><div class="card-header"><h2>{}</h2><a class="btn subtle" href="{base}/ui/libraries/">{}</a></div>
<div class="card-body" style="padding:0;">{}</div></div>
<div class="card" style="margin-top:16px;"><div class="card-header"><h2>{}</h2><a class="btn subtle" href="{base}/ui/me/writes/">{}</a></div>
<div class="card-body"><div class="list-group">{recent_items}</div></div></div>
<div class="card" style="margin-top:16px;"><div class="card-header"><h2>{}</h2></div><div class="card-body"><p class="card-muted">{}</p><a class="btn" href="https://ma3-talk.slack.com">{}</a></div></div>
"#,
        esc(&user.display_name.chars().next().unwrap_or('M').to_string()),
        esc(&user.display_name), esc(&t(&locale,"portal.me.subtitle")),
        esc(&t(&locale,"nav.overview")), esc(&t(&locale,"nav.settings")),
        esc(&t(&locale,"portal.me.connect_title")), esc(&t(&locale,"portal.me.connect_intro")),
        esc(&ui::tr(&locale,"portal.me.connect_prompt",&[("base",&base)])),
        esc(&t(&locale,"portal.me.connect_short_docs")), esc(&t(&locale,"portal.me.onboarding_docs")),
        esc(&t(&locale,"portal.me.my_libraries")), esc(&t(&locale,"portal.me.view_all")),
        ui::table(&[t(&locale,"portal.me.table.name"),t(&locale,"portal.me.table.visibility"),t(&locale,"portal.me.table.access"),t(&locale,"portal.me.table.role")], &lib_rows, &t(&locale,"portal.me.empty_libraries")),
        esc(&t(&locale,"portal.me.recent_contributions")), esc(&t(&locale,"portal.me.view_all")),
        esc(&t(&locale,"portal.me.feedback_title")), esc(&t(&locale,"portal.me.feedback_lead")), esc(&t(&locale,"portal.me.feedback_cta")),
    );
    let page = Page::new(t(&locale,"portal.me.title"), body)
        .subtitle(t(&locale,"portal.me.subtitle"))
        .active("me")
        .user(user.display_name.clone(), user.is_admin);
    Ok(ui::render(&state, &headers, &query, page)?)
}

// ------------------------------------------------------------------- writes

fn per_page(value: Option<&String>) -> i64 {
    value.and_then(|v| v.parse::<i64>().ok()).filter(|v| matches!(v, 10|25|50|100)).unwrap_or(50)
}

fn sort_link(locale: &str, label: &str, column: &str, query: &HashMap<String,String>, base: &str) -> String {
    let _ = locale;
    let current_sort = query.get("sort").map(String::as_str).unwrap_or("created_at");
    let current_dir = query.get("dir").map(String::as_str).unwrap_or("desc");
    let next = if current_sort == column && current_dir == "asc" { "desc" } else { "asc" };
    let mut params: Vec<(String,String)> = query.iter().filter(|(k,_)| k.as_str() != "page").map(|(k,v)|(k.clone(),v.clone())).collect();
    params.retain(|(k,_)| k != "sort" && k != "dir");
    params.push(("sort".into(), column.into()));
    params.push(("dir".into(), next.into()));
    let qs = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(params).finish();
    let arrow = if current_sort == column { if current_dir == "asc" { " ↑" } else { " ↓" } } else { "" };
    format!(r#"<a href="{}/?{}">{}{}</a>"#, esc(base), esc(&qs), esc(label), arrow)
}

pub async fn writes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    if !state.config.portal_auth_enabled() {
        return oidc_required_response(&state, &headers, &query);
    }
    if needs_owner(&state).await { return Ok(redirect("/ui/setup/")); }
    let user = actor(&state, &headers).await?;
    if !user.is_authenticated() { return Ok(login_redirect("/ui/me/writes/")); }
    let locale = locale(&headers, &query);
    let base = ui::base_url(&state, &headers);
    let list_path = format!("{base}/ui/me/writes/");
    let per = per_page(query.get("per_page"));
    let page = query.get("page").and_then(|v| v.parse::<i64>().ok()).unwrap_or(1).max(1);
    let status = match query.get("status").map(String::as_str) { Some("active"|"buffered"|"deleted") => query.get("status").cloned().unwrap_or_else(|| "all".into()), _ => "all".into() };
    let sort = match query.get("sort").map(String::as_str) { Some("record_status"|"library_name"|"report_kind") => query.get("sort").cloned().unwrap(), _ => "created_at".into() };
    let dir = if query.get("dir").map(String::as_str) == Some("asc") { "ASC" } else { "DESC" };
    let status_clause = match status.as_str() {
        "active" => " AND rd.record_id IS NULL AND r.status='active'",
        "buffered" => " AND rd.record_id IS NULL AND r.status='buffered'",
        "deleted" => " AND rd.record_id IS NOT NULL",
        _ => "",
    };
    let count_sql = format!("SELECT COUNT(*) FROM write_audit_log w LEFT JOIN records r ON r.id=w.record_id LEFT JOIN record_deletions rd ON rd.record_id=w.record_id WHERE w.principal_id=?{status_clause}");
    let total: i64 = sqlx::query_scalar(&state.db.sql(&count_sql)).bind(&user.principal_id).fetch_one(&state.db.pool).await.unwrap_or(0);
    let pages = ((total + per - 1) / per).max(1);
    let page = page.min(pages);
    let offset = (page - 1) * per;
    let order = match sort.as_str() { "record_status" => "r.status", "library_name" => "l.name", "report_kind" => "w.report_kind", _ => "w.created_at" };
    let rows_sql = format!(
        "SELECT w.record_id,w.created_at,w.report_kind,w.api_key_id,l.name AS library_name,r.status,r.problem,
                k.key_prefix,CASE WHEN rd.record_id IS NOT NULL THEN 1 ELSE 0 END AS is_deleted
         FROM write_audit_log w LEFT JOIN libraries l ON l.id=w.library_id
         LEFT JOIN records r ON r.id=w.record_id LEFT JOIN api_keys k ON k.key_id=w.api_key_id
         LEFT JOIN record_deletions rd ON rd.record_id=w.record_id
         WHERE w.principal_id=?{status_clause} ORDER BY {order} {dir} LIMIT ? OFFSET ?"
    );
    let rows = sqlx::query(&state.db.sql(&rows_sql)).bind(&user.principal_id).bind(per).bind(offset).fetch_all(&state.db.pool).await?;
    let mut table_rows = Vec::new();
    let mut has_selectable = false;
    for row in rows {
        let rid: Option<String> = row.try_get("record_id").ok();
        let deleted: i64 = row.try_get("is_deleted").unwrap_or(0);
        let rec_status: String = row.try_get::<Option<String>,_>("status").ok().flatten().unwrap_or_else(|| "active".into());
        let problem: String = row.try_get::<Option<String>,_>("problem").ok().flatten().unwrap_or_default();
        let selectable = deleted == 0 && rec_status == "buffered" && rid.is_some();
        if selectable { has_selectable = true; }
        let check = if selectable { format!(r#"<input type="checkbox" name="record_ids" value="{}" form="writes-batch-form"/>"#, esc(rid.as_deref().unwrap_or_default())) } else { String::new() };
        let rec = if deleted != 0 || rid.is_none() {
            format!(r#"<span class="card-muted">{}</span>"#, esc(&t(&locale,"portal.writes.deleted_record")))
        } else {
            format!(r#"<a class="key-link" href="{base}/ui/records/{}/">{}</a>"#, esc(rid.as_deref().unwrap_or_default()), esc(&problem.chars().take(60).collect::<String>()))
        };
        let status_cell = if deleted != 0 { ui::badge(&t(&locale,"status.deleted"),"muted") }
            else if rec_status == "buffered" { ui::badge(&t(&locale,"status.buffered"),"muted") }
            else { ui::badge(&rec_status, if rec_status == "active" {"success"} else {"muted"}) };
        table_rows.push(vec![
            check, esc(&row.try_get::<String,_>("created_at").unwrap_or_default()), rec, status_cell,
            esc(&row.try_get::<Option<String>,_>("library_name").ok().flatten().unwrap_or_default()),
            ui::badge(&row.try_get::<Option<String>,_>("report_kind").ok().flatten().unwrap_or_else(|| "new".into()),"muted"),
            esc(&row.try_get::<Option<String>,_>("key_prefix").ok().flatten().or_else(|| row.try_get::<Option<String>,_>("api_key_id").ok().flatten()).unwrap_or_else(|| "—".into())),
        ]);
    }
    let select_all = if has_selectable { format!(r#"<input type="checkbox" id="writes-select-all" title="{}" aria-label="{}"/>"#, esc(&t(&locale,"portal.writes.select_all_page")), esc(&t(&locale,"portal.writes.select_all_page"))) } else { String::new() };
    let headers_cells = vec![
        select_all,
        sort_link(&locale, &t(&locale,"portal.writes.table.time"), "created_at", &query, &list_path),
        esc(&t(&locale,"portal.writes.table.record")),
        sort_link(&locale, &t(&locale,"portal.writes.table.status"), "record_status", &query, &list_path),
        sort_link(&locale, &t(&locale,"portal.writes.table.library"), "library_name", &query, &list_path),
        sort_link(&locale, &t(&locale,"portal.writes.table.kind"), "report_kind", &query, &list_path),
        esc(&t(&locale,"portal.writes.table.key")),
    ];
    let mut filter = String::from(r#"<div class="filter-pills">"#);
    for (key,label) in [("all","portal.writes.filter.all"),("active","portal.writes.filter.active"),("buffered","portal.writes.filter.buffered"),("deleted","portal.writes.filter.deleted")] {
        filter.push_str(&format!(r#"<a class="{}" href="{}?status={}">{}</a>"#, if status==key {"active"} else {""}, esc(&list_path), key, esc(&t(&locale,label))));
    }
    filter.push_str("</div>");
    let error = query.get("error").cloned().unwrap_or_default();
    let alert = if error.is_empty() { String::new() } else { format!(r#"<div class="alert warning" style="margin-bottom:12px;">{}</div>"#, esc(&error)) };
    let batch = format!(r#"
<form id="writes-batch-form" method="post" action="{base}/ui/me/writes/batch/">
<input type="hidden" name="status" value="{status}"/><input type="hidden" name="sort" value="{sort}"/><input type="hidden" name="dir" value="{dirlower}"/><input type="hidden" name="page" value="{page}"/><input type="hidden" name="per_page" value="{per}"/>
<div id="writes-batch-error" class="alert warning" style="display:none;margin:0;">{select_required}</div>
<div class="batch-bar"><span>{batch_label}</span><button type="submit" name="action" value="publish" class="btn primary">{batch_publish}</button><button type="submit" name="action" value="delete" class="btn danger">{batch_delete}</button></div>
</form>
<script>
(function(){{var all=document.getElementById('writes-select-all');var form=document.getElementById('writes-batch-form');var err=document.getElementById('writes-batch-error');if(all){{all.addEventListener('change',function(){{form.querySelectorAll('input[name=record_ids]').forEach(function(cb){{cb.checked=all.checked;}});}});}}if(form){{form.addEventListener('submit',function(e){{if(!form.querySelector('input[name=record_ids]:checked')){{e.preventDefault();if(err)err.style.display='block';}}}});}}}})();
</script>"#,
        base=esc(&base), status=esc(&status), sort=esc(&sort), dirlower=dir.to_ascii_lowercase(), page=page, per=per,
        select_required=esc(&t(&locale,"portal.writes.select_required")), batch_label=esc(&t(&locale,"portal.writes.batch_label")),
        batch_publish=esc(&t(&locale,"portal.writes.batch_publish")), batch_delete=esc(&t(&locale,"portal.writes.batch_delete")));
    let footer = list_footer(&locale, page, pages, total, &list_path, &query, per);
    let body = format!(r#"{alert}{filter}<div class="card">{batch}<div class="card-body" style="padding:0;">{}</div></div>{footer}"#,
        ui::table(&headers_cells, &table_rows, &t(&locale,"portal.writes.empty")));
    let page = Page::new(t(&locale,"portal.writes.title"), body).subtitle(t(&locale,"portal.writes.subtitle")).active("records").user(user.display_name.clone(), user.is_admin);
    Ok(ui::render(&state, &headers, &query, page)?)
}

fn list_footer(locale: &str, page: i64, pages: i64, total: i64, path: &str, query: &HashMap<String,String>, per: i64) -> String {
    let total_label = ui::tr_count(locale, "shell.list.total", total);
    let mut sizes = String::new();
    for size in [10,25,50,100] {
        let mut params: Vec<(String,String)> = query.iter().filter(|(k,_)| k.as_str() != "page" && k.as_str() != "per_page").map(|(k,v)|(k.clone(),v.clone())).collect();
        if size != 50 { params.push(("per_page".into(), size.to_string())); }
        let qs = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(params).finish();
        sizes.push_str(&format!(r#"<a class="{}" href="{}?{}">{}</a>"#, if size==per {"active"} else {""}, esc(path), esc(&qs), size));
    }
    let mut prev_params = query.clone(); prev_params.remove("page"); if page > 2 { prev_params.insert("page".into(), (page-1).to_string()); }
    let mut next_params = query.clone(); next_params.insert("page".into(), (page+1).to_string());
    let prev_qs = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(prev_params).finish();
    let next_qs = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(next_params).finish();
    let prev = if page > 1 { format!(r#"<a href="{}?{}">{}</a>"#, esc(path), esc(&prev_qs), esc(&ui::tr(locale,"shell.pagination.prev",&[]))) } else { format!("<span>{}</span>", esc(&ui::tr(locale,"shell.pagination.prev",&[]))) };
    let next = if page < pages { format!(r#"<a href="{}?{}">{}</a>"#, esc(path), esc(&next_qs), esc(&ui::tr(locale,"shell.pagination.next",&[]))) } else { format!("<span>{}</span>", esc(&ui::tr(locale,"shell.pagination.next",&[]))) };
    let current = ui::tr(locale,"shell.pagination.current",&[("page",&page.to_string()),("total_pages",&pages.to_string())]);
    let page_size_label = if locale == "en-US" { format!(r#"<span class="page-size">{sizes} per page</span>"#) } else { format!(r#"<span class="page-size">每页 {sizes} 条</span>"#) };
    format!(r#"<div class="list-footer"><span class="list-total">{}</span>{}<div class="pagination">{}<span class="current">{}</span>{}</div></div>"#, esc(&total_label), page_size_label, prev, esc(&current), next)
}

// --------------------------------------------------------------------- votes

pub async fn votes(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    if !state.config.portal_auth_enabled() {
        return oidc_required_response(&state, &headers, &query);
    }
    if needs_owner(&state).await { return Ok(redirect("/ui/setup/")); }
    let user = actor(&state, &headers).await?;
    if !user.is_authenticated() { return Ok(login_redirect("/ui/me/votes/")); }
    let locale = locale(&headers, &query);
    let base = ui::base_url(&state, &headers);
    let list_path = format!("{base}/ui/me/votes/");
    let per = per_page(query.get("per_page"));
    let page = query.get("page").and_then(|v| v.parse::<i64>().ok()).unwrap_or(1).max(1);
    let vote = match query.get("vote").map(String::as_str) { Some("up"|"down") => query.get("vote").cloned().unwrap(), _ => "all".into() };
    let sort = match query.get("sort").map(String::as_str) { Some("vote"|"library_name") => query.get("sort").cloned().unwrap(), _ => "updated_at".into() };
    let dir = if query.get("dir").map(String::as_str) == Some("asc") { "ASC" } else { "DESC" };
    let filter = match vote.as_str() { "up" => " AND f.vote=1", "down" => " AND f.vote=-1", _ => "" };
    let total: i64 = sqlx::query_scalar(&state.db.sql(&format!("SELECT COUNT(*) FROM record_feedback f WHERE f.principal_id=?{filter}")))
        .bind(&user.principal_id).fetch_one(&state.db.pool).await.unwrap_or(0);
    let pages = ((total + per - 1) / per).max(1);
    let page = page.min(pages);
    let offset = (page - 1) * per;
    let order = match sort.as_str() { "vote" => "f.vote", "library_name" => "l.name", _ => "f.updated_at" };
    let rows = sqlx::query(&state.db.sql(&format!(
        "SELECT f.record_id,f.vote,f.updated_at,r.problem,r.status,l.name AS library_name,r.library_id,
                CASE WHEN rd.record_id IS NOT NULL THEN 1 ELSE 0 END AS is_deleted
         FROM record_feedback f LEFT JOIN records r ON r.id=f.record_id LEFT JOIN libraries l ON l.id=r.library_id
         LEFT JOIN record_deletions rd ON rd.record_id=f.record_id
         WHERE f.principal_id=?{filter} ORDER BY {order} {dir} LIMIT ? OFFSET ?"
    ))).bind(&user.principal_id).bind(per).bind(offset).fetch_all(&state.db.pool).await?;
    let mut table_rows = Vec::new();
    for row in rows {
        let rid: Option<String> = row.try_get("record_id").ok();
        let deleted: i64 = row.try_get("is_deleted").unwrap_or(0);
        let status: Option<String> = row.try_get("status").ok().flatten();
        let problem: String = row.try_get::<Option<String>,_>("problem").ok().flatten().unwrap_or_default();
        let rec = if deleted != 0 || rid.is_none() || status.as_deref() != Some("active") {
            format!("{} {}", esc(&problem.chars().take(60).collect::<String>()), ui::badge(&t(&locale,"common.not_available"),"muted"))
        } else {
            format!(r#"<a class="key-link" href="{base}/ui/records/{}/">{}</a>"#, esc(rid.as_deref().unwrap_or_default()), esc(&problem.chars().take(60).collect::<String>()))
        };
        table_rows.push(vec![
            esc(&row.try_get::<String,_>("updated_at").unwrap_or_default()),
            if row.try_get::<i64,_>("vote").unwrap_or(0) > 0 { "👍".into() } else { "👎".into() },
            rec,
            esc(&row.try_get::<Option<String>,_>("library_name").ok().flatten().or_else(|| row.try_get::<Option<String>,_>("library_id").ok().flatten()).unwrap_or_default()),
        ]);
    }
    let headers_cells = vec![
        sort_link(&locale, &t(&locale,"portal.votes.table.time"), "updated_at", &query, &list_path),
        sort_link(&locale, &t(&locale,"portal.votes.table.vote"), "vote", &query, &list_path),
        esc(&t(&locale,"portal.votes.table.record")),
        sort_link(&locale, &t(&locale,"portal.votes.table.library"), "library_name", &query, &list_path),
    ];
    let mut filter_html = String::from(r#"<div class="filter-pills">"#);
    for (key,label) in [("all","portal.votes.filter.all"),("up","portal.votes.filter.up"),("down","portal.votes.filter.down")] {
        filter_html.push_str(&format!(r#"<a class="{}" href="{}?vote={}">{}</a>"#, if vote==key {"active"} else {""}, esc(&list_path), key, esc(&t(&locale,label))));
    }
    filter_html.push_str("</div>");
    let footer = list_footer(&locale, page, pages, total, &list_path, &query, per);
    let body = format!(r#"{filter_html}<div class="card"><div class="card-body" style="padding:0;">{}</div></div>{footer}"#,
        ui::table(&headers_cells, &table_rows, &t(&locale,"portal.votes.empty")));
    let page = Page::new(t(&locale,"portal.votes.title"), body).subtitle(t(&locale,"portal.votes.subtitle")).active("votes").user(user.display_name.clone(), user.is_admin);
    Ok(ui::render(&state, &headers, &query, page)?)
}

// ---------------------------------------------------------------- libraries

pub async fn libraries(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    if needs_owner(&state).await { return Ok(redirect("/ui/setup/")); }
    let user = actor(&state, &headers).await?;
    if !user.is_authenticated() { return Ok(login_redirect("/ui/libraries/")); }
    let locale = locale(&headers, &query);
    let base = ui::base_url(&state, &headers);
    let libs = repo::list_libraries(&state.db, &user.principal_id).await?;
    let mut rows = Vec::new();
    for lib in libs {
        let lid = lib["library_id"].as_str().unwrap_or_default();
        let stats = repo::library_stats(&state.db, lid).await?.unwrap_or_else(|| json!({}));
        rows.push(vec![
            format!(r#"<a class="key-link" href="{base}/ui/libraries/{lid}/">{}</a>"#, esc(lib["name"].as_str().unwrap_or_default())),
            ui::badge(lib["visibility"].as_str().unwrap_or(""), "muted"),
            esc(lib["kind"].as_str().unwrap_or("")),
            stats["records"]["total"].as_i64().unwrap_or(0).to_string(),
        ]);
    }
    let body = format!(r#"<div class="card"><div class="card-body" style="padding:0;">{}</div></div>"#,
        ui::table(&[t(&locale,"portal.me.table.name"),t(&locale,"portal.me.table.visibility"),"Kind".into(),"Records".into()], &rows, &t(&locale,"portal.me.empty_libraries")));
    let page = Page::new(t(&locale,"nav.libraries"), body).active("libraries").user(user.display_name.clone(), user.is_admin);
    Ok(ui::render(&state, &headers, &query, page)?)
}

pub async fn library_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let user = actor(&state, &headers).await?;
    let Some(library) = repo::library(&state.db, &library_id).await? else {
        return Err(ApiError::not_found("library not found"));
    };
    let public = library["visibility"] == "public" || library["kind"] == "community";
    if !user.is_authenticated() && !public {
        return Ok(login_redirect(&format!("/ui/libraries/{library_id}/")));
    }
    let can_read = user.is_admin || user.readable.contains(&library_id) || public;
    if !can_read { return Err(ApiError::not_found("library not found")); }
    let locale = locale(&headers, &query);
    let base = ui::base_url(&state, &headers);
    let stats = repo::library_stats(&state.db, &library_id).await?.unwrap_or_else(|| json!({}));
    let maintainer = crate::server::can_maintain(&state, &user, &library_id).await?;
    let can_write = user.is_admin || user.writable.contains(&library_id);
    let mut body = format!(r#"<div class="card"><div class="card-header"><h2>{}</h2><span>{}</span></div><div class="card-body">
<dl class="kv"><dt>Visibility</dt><dd>{}</dd><dt>Kind</dt><dd>{}</dd><dt>Records</dt><dd>{}</dd><dt>Cases</dt><dd>{}</dd></dl>"#,
        esc(library["name"].as_str().unwrap_or_default()), esc(&library_id),
        esc(library["visibility"].as_str().unwrap_or("")), esc(library["kind"].as_str().unwrap_or("")),
        stats["records"]["total"].as_i64().unwrap_or(0), stats["cases"].as_i64().unwrap_or(0));
    let outcomes = stats["outcomes"].as_array().cloned().unwrap_or_default();
    body.push_str(&format!(r#"<h3>{}</h3><ul>"#, esc(if locale=="en-US" {"Distribution"} else {"分布"})));
    if outcomes.is_empty() {
        body.push_str("<li>—</li>");
    } else {
        for item in outcomes {
            body.push_str(&format!("<li>{}: {}</li>", esc(item["outcome"].as_str().unwrap_or("")), item["count"]));
        }
    }
    body.push_str("</ul>");
    if maintainer {
        let (records, _) = repo::list_library_records(&state.db, &library_id, None, 100, 0).await?;
        let rows = records.iter().map(|record| vec![
            format!(r#"<a class="key-link" href="{base}/ui/records/{}/">{}</a>"#, esc(record["id"].as_str().unwrap_or_default()), esc(record["problem"].as_str().unwrap_or_default())),
            esc(record["status"].as_str().unwrap_or_default()), esc(record["created_at"].as_str().unwrap_or_default()),
        ]).collect::<Vec<_>>();
        body.push_str(&format!(r#"<div style="margin-top:16px;">{}</div><p><a class="btn" href="{base}/ui/libraries/{library_id}/settings/">{}</a> <a class="btn" href="{base}/ui/libraries/{library_id}/grants/">{}</a></p>"#,
            ui::table(&["Record".into(),"Status".into(),"Created".into()], &rows, "No records"),
            esc(&t(&locale,"nav.settings")), esc(&t(&locale,"keys.grants"))));
    } else {
        body.push_str(&format!(r#"<div class="alert info" style="margin-top:16px;">{}</div>"#, esc(if locale=="en-US" {"Sign in to read records in this library."} else {"登录后查看该库记录。"})));
    }
    if can_write && !maintainer {
        body.push_str(&format!(r#"<p><a class="btn" href="{base}/ui/me/writes/">{}</a></p>"#, esc(&t(&locale,"nav.records"))));
    }
    body.push_str("</div></div>");
    let mut page = Page::new(library["name"].as_str().unwrap_or("Library"), body).active("libraries");
    if user.is_authenticated() {
        page = page.user(user.display_name.clone(), user.is_admin);
    }
    Ok(ui::render(&state, &headers, &query, page)?)
}

// ------------------------------------------------------------------- record

pub async fn record(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(record_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    if needs_owner(&state).await { return Ok(redirect("/ui/setup/")); }
    let user = actor(&state, &headers).await?;
    if !user.is_authenticated() { return Ok(login_redirect(&format!("/ui/records/{record_id}/"))); }
    let locale = locale(&headers, &query);
    let base = ui::base_url(&state, &headers);
    let record = readable_record(&state, &user, &record_id).await?;
    let payload = record_payload_value(&state, &record_id).await?;
    let is_owner = record["created_by"].as_str() == Some(user.principal_id.as_str());
    let library_id = record["library_id"].as_str().unwrap_or_default();
    let maintainer = crate::server::can_maintain(&state, &user, &library_id).await?;
    let status = record["status"].as_str().unwrap_or("");
    let feedback = sqlx::query(&state.db.sql(
        "SELECT SUM(CASE WHEN vote=1 THEN 1 ELSE 0 END) AS up, SUM(CASE WHEN vote=-1 THEN 1 ELSE 0 END) AS down
         FROM record_feedback WHERE record_id=?"
    )).bind(&record_id).fetch_one(&state.db.pool).await?;
    let up: i64 = feedback.try_get::<Option<i64>,_>("up").ok().flatten().unwrap_or(0);
    let down: i64 = feedback.try_get::<Option<i64>,_>("down").ok().flatten().unwrap_or(0);
    let mut actions = String::new();
    if status == "buffered" && (is_owner || maintainer) {
        actions.push_str(&format!(r#"<form method="post" action="{base}/ui/records/{record_id}/publish"><button class="btn primary" type="submit">Publish</button></form>"#));
    }
    if is_owner {
        actions.push_str(&format!(r#"<form method="post" action="{base}/ui/records/{record_id}/delete"><button class="btn danger" type="submit">Delete</button></form>"#));
    }
    let evidence = payload.get("evidence").cloned().unwrap_or_else(|| json!([]));
    let action_items = payload.get("actions").cloned().unwrap_or_else(|| json!([]));
    let body = format!(r#"
<div class="breadcrumb"><a href="{base}/ui/libraries/{library_id}/">{}</a> / {record_id}</div>
<div class="card"><div class="card-header"><h2>{}</h2><span>{}</span></div><div class="card-body">
<p><strong>Outcome:</strong> {}</p><p><strong>Summary:</strong> {}</p>
<dl class="kv"><dt>Status</dt><dd>{}</dd><dt>Created</dt><dd>{}</dd><dt>Feedback</dt><dd>👍 {} · 👎 {}</dd></dl>
<p><a class="btn" href="{base}/ui/records/{record_id}/feedback?vote=up">👍</a> <a class="btn" href="{base}/ui/records/{record_id}/feedback?vote=down">👎</a> <a class="btn" href="{base}/ui/records/{record_id}/feedback?vote=clear">{}</a></p>
<div class="actions" style="margin-top:12px;">{actions}</div>
<h3 style="margin-top:20px;">Evidence</h3><pre>{}</pre>
<h3>Actions</h3><pre>{}</pre>
</div></div>"#,
        esc(&t(&locale,"nav.libraries")),
        esc(record["problem"].as_str().unwrap_or_default()), esc(&status),
        esc(record["outcome"].as_str().unwrap_or_default()), esc(record["result_summary"].as_str().unwrap_or_default()),
        esc(status), esc(record["created_at"].as_str().unwrap_or_default()), up, down, esc(&t(&locale,"common.delete")),
        esc(&serde_json::to_string_pretty(&evidence).unwrap_or_default()),
        esc(&serde_json::to_string_pretty(&action_items).unwrap_or_default()),
    );
    let page = Page::new(record["problem"].as_str().unwrap_or("Record"), body).active("records").user(user.display_name.clone(), user.is_admin);
    Ok(ui::render(&state, &headers, &query, page)?)
}

#[derive(Deserialize)]
pub struct FeedbackForm { vote: Option<String> }

pub async fn record_feedback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(record_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let user = actor(&state, &headers).await?;
    if !user.is_authenticated() { return Ok(login_redirect(&format!("/ui/records/{record_id}/"))); }
    crate::server::assert_mutating_auth(&state, &headers, &user)?;
    let form_vote = url::form_urlencoded::parse(&body)
        .into_owned()
        .find(|(key, _)| key == "vote")
        .map(|(_, value)| value);
    let vote = form_vote.or_else(|| query.get("vote").cloned()).unwrap_or_default();
    let stamp = chrono::Utc::now().to_rfc3339();
    match vote.as_str() {
        "clear" => { sqlx::query(&state.db.sql("DELETE FROM record_feedback WHERE record_id=? AND principal_id=?"))
            .bind(&record_id).bind(&user.principal_id).execute(&state.db.pool).await?; }
        "up" | "down" => {
            let value = if vote == "up" { 1 } else { -1 };
            sqlx::query(&state.db.sql(
                "INSERT INTO record_feedback(record_id,principal_id,vote,created_at,updated_at)
                 VALUES (?,?,?,?,?) ON CONFLICT(record_id,principal_id) DO UPDATE SET vote=excluded.vote,updated_at=excluded.updated_at"
            )).bind(&record_id).bind(&user.principal_id).bind(value).bind(&stamp).bind(&stamp)
            .execute(&state.db.pool).await?;
        }
        _ => return Err(ApiError::bad_request("vote must be up, down or clear")),
    }
    Ok(redirect(&format!("/ui/records/{record_id}/")))
}

// --------------------------------------------------------------------- keys

pub async fn keys_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    if !state.config.portal_auth_enabled() {
        return oidc_required_response(&state, &headers, &query);
    }
    if needs_owner(&state).await { return Ok(redirect("/ui/setup/")); }
    let user = actor(&state, &headers).await?;
    if !user.is_authenticated() { return Ok(login_redirect("/ui/keys/")); }
    if !repo::display_name_locked(&state.db, &user.principal_id).await.unwrap_or(false) {
        return Ok(redirect("/ui/me/setup/?next=%2Fui%2Fkeys%2F"));
    }
    let locale = locale(&headers, &query);
    let base = ui::base_url(&state, &headers);
    let personal = repo::ensure_personal_library(&state.db, &user.principal_id, &user.display_name, None).await?;
    let keys = repo::list_api_keys(&state.db, &state.config, &user.principal_id).await?;
    let org_rows = sqlx::query(&state.db.sql(
        "SELECT o.id,o.name,o.kind FROM organizations o JOIN org_members m ON m.org_id=o.id
         WHERE m.principal_id=? AND m.seat_status='active' ORDER BY o.kind,o.name",
    )).bind(&user.principal_id).fetch_all(&state.db.pool).await?;
    let mut billing_options = String::new();
    for row in org_rows {
        let id = row.try_get::<String,_>("id").unwrap_or_default();
        let name = row.try_get::<String,_>("name").unwrap_or_default();
        let kind = row.try_get::<String,_>("kind").unwrap_or_default();
        billing_options.push_str(&format!(r#"<option value="{}">{} ({})</option>"#, esc(&id), esc(&name), esc(&kind)));
    }
    let mut rows = Vec::new();
    for key in keys {
        let key_id = key["key_id"].as_str().unwrap_or_default();
        let grants = key["grants"].as_array().map(|items| items.iter().filter_map(|g| Some(format!("{}({})", g["library_id"].as_str()?, g["role"].as_str()?))).collect::<Vec<_>>().join(", ")).unwrap_or_default();
        let plaintext = key["plaintext_key"].as_str().unwrap_or_default();
        let copy = if plaintext.is_empty() {
            String::new()
        } else {
            format!(
                r#"<input class="copy-src" type="text" readonly value="{}" tabindex="-1" aria-hidden="true"/><button type="button" class="btn sm" onclick="ma3CopyFrom(this)">{}</button>"#,
                esc(plaintext),
                esc(&t(&locale, "common.copy")),
            )
        };
        let delete = format!(
            r#"<form method="post" action="{base}/ui/keys/{key_id}/delete" onsubmit="return confirm('{}');"><button class="btn sm danger" type="submit">{}</button></form>"#,
            esc(&t(&locale, "keys.delete_confirm")),
            esc(&t(&locale, "common.delete")),
        );
        rows.push(vec![
            format!(r#"<a class="key-link" href="{base}/ui/keys/{key_id}">{}</a>"#, esc(key["label"].as_str().unwrap_or(key_id))),
            format!("<code>{}</code>", esc(key["key_prefix"].as_str().unwrap_or(""))),
            esc(&grants),
            esc(key["last_used_at"].as_str().unwrap_or("—")),
            format!(r#"<div class="cell-actions">{copy}{delete}</div>"#),
        ]);
    }
    let body = format!(r#"
<div class="split"><div class="card"><div class="card-header"><h2>{}</h2></div><div class="card-body">
<div style="padding-bottom:16px;">{}</div>
<form method="post" action="{base}/ui/keys/create"><div class="key-create-row"><span class="key-create-label">{}</span>
<input class="key-create-input" type="text" name="label" value="my-laptop-agent" maxlength="120"/>
<select name="billing_org_id">{billing_options}</select>
<button class="btn primary" type="submit">{}</button></div></form>
</div></div>
<div class="card"><div class="card-header"><h2>{}</h2></div><div class="card-body"><code>{}</code><div style="margin-top:8px;">{}</div></div></div></div>"#,
        esc(&t(&locale,"keys.management")),
        ui::table(&[t(&locale,"keys.table.name"),t(&locale,"keys.table.prefix"),t(&locale,"keys.table.grants"),t(&locale,"keys.table.last_used"),"".into()], &rows, &format!("{} {}", t(&locale,"keys.empty"), t(&locale,"keys.empty_hint"))),
        esc(&t(&locale,"keys.label")), esc(&t(&locale,"keys.create_new")),
        esc(&t(&locale,"keys.personal_library")), esc(personal["library_id"].as_str().unwrap_or_default()), esc(personal["name"].as_str().unwrap_or_default()),
    );
    let page = Page::new(t(&locale,"keys.title"), body).subtitle(t(&locale,"keys.subtitle")).active("keys").user(user.display_name.clone(), user.is_admin);
    Ok(ui::render(&state, &headers, &query, page)?)
}

#[derive(Deserialize)]
pub struct KeyEditForm {
    label: String,
    #[serde(default)]
    grant_personal: String,
    #[serde(default)]
    grant_community: String,
}

pub async fn key_edit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key_id): Path<String>,
    Form(form): Form<KeyEditForm>,
) -> Result<Response, ApiError> {
    let user = actor(&state, &headers).await?;
    if !user.is_authenticated() {
        return Ok(login_redirect(&format!("/ui/keys/{key_id}")));
    }
    crate::server::assert_mutating_auth(&state, &headers, &user)?;
    let personal = repo::ensure_personal_library(&state.db, &user.principal_id, &user.display_name, None).await?;
    let personal_id = personal["library_id"].as_str().unwrap_or_default().to_owned();
    let plan = repo::principal_plan_code(&state.db, &user.principal_id).await;
    let mut grants = Vec::new();
    for (library_id, role) in [
        (personal_id.clone(), form.grant_personal.as_str()),
        (crate::schema::DEFAULT_LIBRARY_ID.to_owned(), form.grant_community.as_str()),
    ] {
        if role.is_empty() || role == "none" {
            continue;
        }
        if !matches!(role, "reader" | "writer") {
            return Err(ApiError::bad_request("invalid grant role"));
        }
        if plan != "pro" && library_id == crate::schema::DEFAULT_LIBRARY_ID && role != "writer" {
            return Err(ApiError::bad_request(
                "free tier requires Community Library writer grant; upgrade to customize",
            ));
        }
        grants.push((library_id, role.to_owned()));
    }
    if grants.is_empty() {
        return Err(ApiError::bad_request("at least one library grant is required"));
    }
    repo::update_key(
        &state.db,
        &state.config,
        &user.principal_id,
        &key_id,
        Some(&form.label),
        Some(grants),
    )
    .await?;
    Ok(redirect303(&format!("/ui/keys/{key_id}")))
}

pub async fn key_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let user = actor(&state, &headers).await?;
    if !user.is_authenticated() { return Ok(login_redirect(&format!("/ui/keys/{key_id}"))); }
    if !repo::display_name_locked(&state.db, &user.principal_id).await.unwrap_or(false) {
        return Ok(redirect(&format!("/ui/me/setup/?next={}", url::form_urlencoded::byte_serialize(format!("/ui/keys/{key_id}").as_bytes()).collect::<String>())));
    }
    let locale = locale(&headers, &query);
    let base = ui::base_url(&state, &headers);
    let key = repo::public_key(&state.db, &state.config, &key_id).await?
        .ok_or_else(|| ApiError::not_found("key not found"))?;
    let plaintext = key["plaintext_key"].as_str().unwrap_or("(unavailable)");
    let personal = repo::personal_library_id(&user.principal_id);
    let mut personal_role = "none".to_owned();
    let mut community_role = "none".to_owned();
    for grant in key["grants"].as_array().cloned().unwrap_or_default() {
        let library = grant["library_id"].as_str().unwrap_or_default();
        let role = grant["role"].as_str().unwrap_or("none");
        if library == personal { personal_role = role.to_owned(); }
        if library == crate::schema::DEFAULT_LIBRARY_ID { community_role = role.to_owned(); }
    }
    let option = |value: &str, selected: &str, label: &str| {
        format!(r#"<option value="{value}"{}>{}</option>"#, if value == selected { " selected" } else { "" }, esc(label))
    };
    let role_options = |selected: &str| {
        format!("{}{}{}",
            option("none", selected, &t(&locale,"common.none")),
            option("reader", selected, "reader"),
            option("writer", selected, "writer"))
    };
    let grants_html = format!(
        r#"<div class="grant-picker"><table><thead><tr><th>{}</th><th>{}</th></tr></thead><tbody>
<tr><td>{}</td><td><select name="grant_community">{}</select></td></tr>
<tr><td>{}<br/><code>{}</code></td><td><select name="grant_personal">{}</select></td></tr>
</tbody></table></div>"#,
        esc(&t(&locale,"keys.grant.library_header")), esc(&t(&locale,"keys.grant.permission_header")),
        esc(&t(&locale,"keys.grant.community_name")), role_options(&community_role),
        esc(&t(&locale,"keys.personal_library")), esc(&personal), role_options(&personal_role)
    );
    let body = format!(r#"
<div class="breadcrumb"><a href="{base}/ui/keys/">{}</a> / {}</div>
<div class="card"><div class="card-header"><h2>{}</h2></div><div class="card-body">
<div class="copy-row"><input class="copy-input" type="text" readonly value="{}" onclick="this.select();"/><button type="button" class="btn primary" onclick="ma3CopyFrom(this)">{}</button></div>
<form method="post" action="{base}/ui/keys/{key_id}/edit" style="margin-top:16px;">
<div class="key-label-row"><input type="text" name="label" value="{}" maxlength="120"/></div>
<div class="key-detail-section"><h3>{}</h3>{grants_html}</div>
<div class="form-footer"><a class="btn" href="{base}/ui/keys/">{}</a><button class="btn primary" type="submit">{}</button></div>
</form>
<form method="post" action="{base}/ui/keys/{key_id}/delete" style="margin-top:24px;"><button class="btn danger" type="submit">{}</button></form>
</div></div>"#,
        esc(&t(&locale,"keys.title")), esc(&key_id), esc(key["label"].as_str().unwrap_or(&key_id)),
        esc(plaintext), esc(&t(&locale,"common.copy")), esc(key["label"].as_str().unwrap_or("")),
        esc(&t(&locale,"keys.grants")), esc(&t(&locale,"keys.back_to_list")),
        esc(&t(&locale,"common.save")), esc(&t(&locale,"keys.delete_key")),
    );
    let page = Page::new(key["label"].as_str().unwrap_or("API key"), body).subtitle(t(&locale,"keys.detail.subtitle")).active("keys").user(user.display_name.clone(), user.is_admin);
    Ok(ui::render(&state, &headers, &query, page)?)
}

pub async fn writes_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let user = actor(&state, &headers).await?;
    if !user.is_authenticated() {
        return Ok(login_redirect("/ui/me/writes/"));
    }
    crate::server::assert_mutating_auth(&state, &headers, &user)?;
    let form: Vec<(String, String)> = url::form_urlencoded::parse(&body).into_owned().collect();
    let value = |key: &str| form.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    let action = value("action").unwrap_or_default();
    let record_ids: Vec<String> = form.iter().filter(|(k, _)| k == "record_ids").map(|(_, v)| v.clone()).filter(|v| !v.is_empty()).collect();
    let mut query: Vec<(String, String)> = ["status", "sort", "dir", "page", "per_page"].iter().filter_map(|key| value(key).map(|v| (key.to_string(), v))).collect();
    if !matches!(action.as_str(), "publish" | "delete") || record_ids.is_empty() {
        query.push(("error".into(), "请先选择至少一条记录".into()));
        let qs = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(query).finish();
        return Ok(redirect303(&format!("/ui/me/writes/?{qs}")));
    }
    for record_id in record_ids {
        if action == "publish" {
            sqlx::query(&state.db.sql(
                "UPDATE records SET status='active',publish_at=NULL WHERE id=? AND created_by=? AND status='buffered'",
            )).bind(&record_id).bind(&user.principal_id).execute(&state.db.pool).await?;
            sqlx::query(&state.db.sql("UPDATE record_search_index SET status='active',updated_at=? WHERE record_id=?"))
                .bind(chrono::Utc::now().to_rfc3339()).bind(&record_id).execute(&state.db.pool).await?;
        } else {
            sqlx::query(&state.db.sql(
                "DELETE FROM records WHERE id=? AND created_by=? AND status='buffered'",
            )).bind(&record_id).bind(&user.principal_id).execute(&state.db.pool).await?;
            sqlx::query(&state.db.sql("DELETE FROM record_search_index WHERE record_id=?"))
                .bind(&record_id).execute(&state.db.pool).await?;
        }
    }
    let qs = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(query).finish();
    Ok(redirect303(&format!("/ui/me/writes/?{qs}")))
}
