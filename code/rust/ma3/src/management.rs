//! Organization, invite, local-admin, billing and Observatory APIs.
//!
//! These handlers preserve the existing JSON shapes and permission boundaries
//! from the Python services while keeping all writes in SQLite/PostgreSQL.
use crate::auth::{self, Actor};
use crate::repo;
use crate::server::{ApiError, AppState, assert_mutating_auth, esc, page, redirect};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
};
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::HashMap;

fn now() -> String {
    Utc::now().to_rfc3339()
}

async fn require_actor(state: &AppState, headers: &HeaderMap) -> Result<Actor, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, headers).await?;
    if !actor.is_authenticated() {
        return Err(ApiError::unauthorized("authentication required"));
    }
    Ok(actor)
}

async fn require_admin(state: &AppState, headers: &HeaderMap) -> Result<Actor, ApiError> {
    let actor = require_actor(state, headers).await?;
    if !actor.is_admin {
        return Err(ApiError::forbidden("administrator access required"));
    }
    Ok(actor)
}

async fn org_row(state: &AppState, org_id: &str) -> Result<Option<Value>, ApiError> {
    let row = sqlx::query(&state.db.sql(
        "SELECT id,name,kind,owner_principal_id,billing_account_id FROM organizations WHERE id=?",
    ))
    .bind(org_id)
    .fetch_optional(&state.db.pool)
    .await?;
    Ok(row.map(|row| {
        json!({
            "id": row.try_get::<String,_>("id").unwrap_or_default(),
            "name": row.try_get::<String,_>("name").unwrap_or_default(),
            "kind": row.try_get::<String,_>("kind").unwrap_or_else(|_| "custom".to_owned()),
            "owner_principal_id": row.try_get::<Option<String>,_>("owner_principal_id").ok().flatten(),
            "billing_account_id": row.try_get::<Option<String>,_>("billing_account_id").ok().flatten(),
        })
    }))
}

async fn org_member(state: &AppState, org_id: &str, principal_id: &str) -> Result<Option<Value>, ApiError> {
    let row = sqlx::query(&state.db.sql(
        "SELECT org_id,principal_id,role,seat_status,joined_at,alias FROM org_members
         WHERE org_id=? AND principal_id=?",
    ))
    .bind(org_id)
    .bind(principal_id)
    .fetch_optional(&state.db.pool)
    .await?;
    Ok(row.map(|row| {
        json!({
            "org_id": row.try_get::<String,_>("org_id").unwrap_or_default(),
            "principal_id": row.try_get::<String,_>("principal_id").unwrap_or_default(),
            "role": row.try_get::<String,_>("role").unwrap_or_default(),
            "seat_status": row.try_get::<String,_>("seat_status").unwrap_or_default(),
            "joined_at": row.try_get::<String,_>("joined_at").unwrap_or_default(),
            "alias": row.try_get::<Option<String>,_>("alias").ok().flatten(),
        })
    }))
}

async fn assert_org_active(state: &AppState, org_id: &str, principal_id: &str) -> Result<Value, ApiError> {
    let member = org_member(state, org_id, principal_id).await?;
    match member {
        Some(member) if member["seat_status"] == "active" => Ok(member),
        _ => Err(ApiError::not_found("organization not found")),
    }
}

async fn assert_org_admin(state: &AppState, org_id: &str, principal_id: &str) -> Result<Value, ApiError> {
    let member = assert_org_active(state, org_id, principal_id).await?;
    if member["role"] != "admin" {
        return Err(ApiError::not_found("organization not found"));
    }
    Ok(member)
}

fn public_org(org: &Value, member: Option<&Value>) -> Value {
    json!({
        "id": org["id"],
        "name": org["name"],
        "kind": org["kind"],
        "owner_principal_id": org["owner_principal_id"],
        "billing_account_id": org["billing_account_id"],
        "role": member.and_then(|m| m.get("role")).cloned().unwrap_or(Value::Null),
        "seat_status": member.and_then(|m| m.get("seat_status")).cloned().unwrap_or(Value::Null),
        "joined_at": member.and_then(|m| m.get("joined_at")).cloned().unwrap_or(Value::Null),
    })
}

fn public_member(member: Value, display_name: Option<String>) -> Value {
    json!({
        "org_id": member["org_id"],
        "principal_id": member["principal_id"],
        "display_name": display_name,
        "alias": member["alias"],
        "role": member["role"],
        "seat_status": member["seat_status"],
        "joined_at": member["joined_at"],
    })
}

async fn display_name(state: &AppState, principal_id: &str) -> Option<String> {
    repo::get_principal_display_name(&state.db, principal_id).await
}

// ------------------------------------------------------------------ orgs API

pub async fn api_list_orgs(State(state): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    if actor.principal_id == state.config.bootstrap_principal_id {
        return Err(ApiError::forbidden("bootstrap key cannot manage organizations"));
    }
    repo::ensure_personal_org(&state.db, &actor.principal_id, &actor.display_name).await?;
    let rows = sqlx::query(&state.db.sql(
        "SELECT o.id,o.name,o.kind,o.owner_principal_id,o.billing_account_id,
                m.role,m.seat_status,m.joined_at
         FROM organizations o JOIN org_members m ON m.org_id=o.id
         WHERE m.principal_id=? AND m.seat_status='active'
         ORDER BY o.kind,o.name",
    ))
    .bind(&actor.principal_id)
    .fetch_all(&state.db.pool)
    .await?;
    let orgs: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.try_get::<String,_>("id").unwrap_or_default(),
                "name": row.try_get::<String,_>("name").unwrap_or_default(),
                "kind": row.try_get::<String,_>("kind").unwrap_or_default(),
                "owner_principal_id": row.try_get::<Option<String>,_>("owner_principal_id").ok().flatten(),
                "billing_account_id": row.try_get::<Option<String>,_>("billing_account_id").ok().flatten(),
                "role": row.try_get::<String,_>("role").unwrap_or_default(),
                "seat_status": row.try_get::<String,_>("seat_status").unwrap_or_default(),
                "joined_at": row.try_get::<String,_>("joined_at").unwrap_or_default(),
            })
        })
        .collect();
    Ok(Json(json!({"orgs": orgs})))
}

#[derive(Deserialize)]
pub struct CreateOrgBody {
    name: String,
}

fn normalize_org_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.chars().count() < 2 {
        return Err(ApiError::bad_request("organization name must be at least 2 characters"));
    }
    if name.chars().count() > 80 {
        return Err(ApiError::bad_request("organization name must be at most 80 characters"));
    }
    if name.chars().any(char::is_control) {
        return Err(ApiError::bad_request("organization name contains invalid characters"));
    }
    Ok(name)
}

async fn created_team_org_count(state: &AppState, principal_id: &str) -> Result<i64, ApiError> {
    Ok(sqlx::query_scalar(&state.db.sql(
        "SELECT COUNT(*) FROM organizations WHERE kind='team' AND owner_principal_id=?",
    ))
    .bind(principal_id)
    .fetch_one(&state.db.pool)
    .await?)
}

async fn creation_quota(state: &AppState, actor: &Actor) -> Result<Value, ApiError> {
    let plan = if actor.is_admin {
        "admin".to_owned()
    } else if state.config.paid_principal_ids.iter().any(|id| id == &actor.principal_id)
        || repo::principal_plan_code(&state.db, &actor.principal_id).await == "pro"
    {
        "pro".to_owned()
    } else {
        "free".to_owned()
    };
    let plan_limit = match plan.as_str() {
        "admin" => 100i64,
        "pro" => 1,
        _ => 0,
    };
    let platform_limit = 100i64;
    let owned = created_team_org_count(&state, &actor.principal_id).await?;
    let limit = plan_limit.min(platform_limit);
    let remaining = (limit - owned).max(0);
    let allowed = owned < limit;
    let reason = if allowed {
        Value::Null
    } else if limit == 0 {
        json!("upgrade_required")
    } else if owned >= platform_limit {
        json!("platform_limit_reached")
    } else {
        json!("plan_limit_reached")
    };
    Ok(json!({
        "plan_code": plan,
        "owned": owned,
        "plan_limit": plan_limit,
        "platform_limit": platform_limit,
        "limit": limit,
        "remaining": remaining,
        "allowed": allowed,
        "reason": reason,
    }))
}

pub async fn api_create_org(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateOrgBody>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    let quota = creation_quota(&state, &actor).await?;
    if quota["allowed"] != Value::Bool(true) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            json!({"error":"team_org_upgrade_required","message":"team organization creation is not available on this plan"}),
        ));
    }
    let name = normalize_org_name(&body.name)?;
    let org_id = repo::new_id("org");
    let created = now();
    sqlx::query(&state.db.sql(
        "INSERT INTO organizations(id,name,kind,owner_principal_id) VALUES (?,?,'team',?)",
    ))
    .bind(&org_id)
    .bind(&name)
    .bind(&actor.principal_id)
    .execute(&state.db.pool)
    .await?;
    sqlx::query(&state.db.sql(
        "INSERT INTO org_members(org_id,principal_id,role,seat_status,joined_at)
         VALUES (?,?,'admin','active',?)",
    ))
    .bind(&org_id)
    .bind(&actor.principal_id)
    .bind(&created)
    .execute(&state.db.pool)
    .await?;
    repo::ensure_org_billing_account(&state.db, &org_id, "team_stub").await?;
    let org = org_row(&state, &org_id).await?.unwrap_or_else(|| json!({}));
    let member = org_member(&state, &org_id, &actor.principal_id).await?;
    Ok((
        StatusCode::CREATED,
        Json(public_org(&org, member.as_ref())),
    )
        .into_response())
}

pub async fn api_org_creation_quota(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    Ok(Json(creation_quota(&state, &actor).await?))
}

pub async fn api_get_org(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    let member = assert_org_active(&state, &org_id, &actor.principal_id).await?;
    let org = org_row(&state, &org_id)
        .await?
        .ok_or_else(|| ApiError::not_found("organization not found"))?;
    let members: i64 = sqlx::query_scalar(&state.db.sql(
        "SELECT COUNT(*) FROM org_members WHERE org_id=? AND seat_status='active'",
    ))
    .bind(&org_id)
    .fetch_one(&state.db.pool)
    .await?;
    let storage = org_storage(&state, &org_id).await?;
    let libraries = org_libraries(&state, &org_id).await?;
    let mut payload = public_org(&org, Some(&member));
    payload["members_count"] = json!(members);
    payload["storage_bytes"] = json!(storage);
    payload["libraries"] = json!(libraries);
    Ok(Json(payload))
}

pub async fn api_org_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_org_active(&state, &org_id, &actor.principal_id).await?;
    let org = org_row(&state, &org_id)
        .await?
        .ok_or_else(|| ApiError::not_found("organization not found"))?;
    let members: i64 = sqlx::query_scalar(&state.db.sql(
        "SELECT COUNT(*) FROM org_members WHERE org_id=? AND seat_status='active'",
    ))
    .bind(&org_id)
    .fetch_one(&state.db.pool)
    .await?;
    Ok(Json(json!({
        "id": org["id"],
        "name": org["name"],
        "kind": org["kind"],
        "billing_account_id": org["billing_account_id"],
        "owner_principal_id": org["owner_principal_id"],
        "members_count": members,
        "storage_bytes": org_storage(&state, &org_id).await?,
    })))
}

async fn org_storage(state: &AppState, org_id: &str) -> Result<i64, ApiError> {
    let payload_length = if state.config.database_backend() == "postgresql" {
        "LENGTH(COALESCE(r.payload_json::text,''))"
    } else {
        "LENGTH(COALESCE(r.payload_json,''))"
    };
    let used: Option<i64> = sqlx::query_scalar(&state.db.sql(&format!(
        "SELECT SUM(LENGTH(r.problem)+LENGTH(r.outcome)+LENGTH(r.result_summary)+{payload_length})
         FROM records r JOIN libraries l ON l.id=r.library_id WHERE l.org_id=?"
    )))
    .bind(org_id)
    .fetch_one(&state.db.pool)
    .await?;
    Ok(used.unwrap_or(0))
}

async fn org_libraries(state: &AppState, org_id: &str) -> Result<Vec<Value>, ApiError> {
    let rows = sqlx::query(&state.db.sql(
        "SELECT id,name,visibility,kind,org_id,write_buffer_hours FROM libraries WHERE org_id=? ORDER BY name",
    ))
    .bind(org_id)
    .fetch_all(&state.db.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let id = row.try_get::<String, _>("id").unwrap_or_default();
            json!({
                "id": id,
                "library_id": id,
                "name": row.try_get::<String,_>("name").unwrap_or_default(),
                "visibility": row.try_get::<String,_>("visibility").unwrap_or_default(),
                "kind": row.try_get::<String,_>("kind").unwrap_or_default(),
                "org_id": row.try_get::<String,_>("org_id").unwrap_or_default(),
                "write_buffer_hours": row.try_get::<i64,_>("write_buffer_hours").unwrap_or(24),
            })
        })
        .collect())
}

pub async fn api_list_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_org_active(&state, &org_id, &actor.principal_id).await?;
    let rows = sqlx::query(&state.db.sql(
        "SELECT m.org_id,m.principal_id,m.role,m.seat_status,m.joined_at,m.alias,p.display_name
         FROM org_members m LEFT JOIN principals p ON p.id=m.principal_id
         WHERE m.org_id=? ORDER BY m.joined_at",
    ))
    .bind(&org_id)
    .fetch_all(&state.db.pool)
    .await?;
    let members: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            public_member(
                json!({
                    "org_id": row.try_get::<String,_>("org_id").unwrap_or_default(),
                    "principal_id": row.try_get::<String,_>("principal_id").unwrap_or_default(),
                    "role": row.try_get::<String,_>("role").unwrap_or_default(),
                    "seat_status": row.try_get::<String,_>("seat_status").unwrap_or_default(),
                    "joined_at": row.try_get::<String,_>("joined_at").unwrap_or_default(),
                    "alias": row.try_get::<Option<String>,_>("alias").ok().flatten(),
                }),
                row.try_get::<Option<String>, _>("display_name").ok().flatten(),
            )
        })
        .collect();
    Ok(Json(json!({"org_id": org_id, "members": members})))
}

#[derive(Deserialize)]
pub struct AddMemberBody {
    principal_id: Option<String>,
    username: Option<String>,
    display_name: Option<String>,
    #[serde(default = "member_role")]
    role: String,
    alias: Option<String>,
}

fn member_role() -> String {
    "member".to_owned()
}

async fn resolve_principal(
    state: &AppState,
    principal_id: Option<&str>,
    username: Option<&str>,
    display_name: Option<&str>,
) -> Result<String, ApiError> {
    if let Some(id) = principal_id.filter(|id| !id.trim().is_empty()) {
        if sqlx::query(&state.db.sql("SELECT 1 FROM principals WHERE id=?"))
            .bind(id)
            .fetch_optional(&state.db.pool)
            .await?
            .is_none()
        {
            return Err(ApiError::not_found("principal not found"));
        }
        return Ok(id.to_owned());
    }
    if let Some(username) = username.filter(|u| !u.trim().is_empty()) {
        let account = repo::get_local_account(&state.db, &username.to_ascii_lowercase())
            .await?
            .ok_or_else(|| ApiError::not_found(json!({"error":"member_not_found","message":"no local account with that username"})))?;
        return Ok(account["principal_id"].as_str().unwrap_or_default().to_owned());
    }
    if let Some(name) = display_name.filter(|n| !n.trim().is_empty()) {
        let id: Option<String> = sqlx::query_scalar(&state.db.sql(
            "SELECT id FROM principals WHERE kind='user' AND lower(display_name)=lower(?)",
        ))
        .bind(name.split_whitespace().collect::<Vec<_>>().join(" "))
        .fetch_optional(&state.db.pool)
        .await?;
        return id.ok_or_else(|| ApiError::not_found(json!({"error":"member_not_found","message":"no user with that display name"})));
    }
    Err(ApiError::bad_request(
        json!({"error":"member_target_required","message":"principal_id, username, or display_name is required"}),
    ))
}

async fn count_org_admins(state: &AppState, org_id: &str) -> Result<i64, ApiError> {
    Ok(sqlx::query_scalar(&state.db.sql(
        "SELECT COUNT(*) FROM org_members WHERE org_id=? AND seat_status='active' AND role='admin'",
    ))
    .bind(org_id)
    .fetch_one(&state.db.pool)
    .await?)
}

async fn assert_not_last_admin(state: &AppState, org_id: &str, target: &str) -> Result<(), ApiError> {
    let target_role: Option<String> = sqlx::query_scalar(&state.db.sql(
        "SELECT role FROM org_members WHERE org_id=? AND principal_id=? AND seat_status='active'",
    ))
    .bind(org_id)
    .bind(target)
    .fetch_optional(&state.db.pool)
    .await?;
    if target_role.as_deref() == Some("admin") && count_org_admins(state, org_id).await? <= 1 {
        return Err(ApiError::forbidden(
            json!({"error":"last_org_admin","message":"cannot remove or demote the only organization admin"}),
        ));
    }
    Ok(())
}

fn normalize_alias(raw: Option<&str>, allow_empty: bool) -> Result<Option<String>, ApiError> {
    let Some(raw) = raw else { return Ok(None) };
    let alias = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if alias.is_empty() {
        return if allow_empty {
            Ok(None)
        } else {
            Err(ApiError::bad_request("alias must not be empty"))
        };
    }
    if alias.chars().count() > 32 || alias.chars().any(char::is_control) {
        return Err(ApiError::bad_request("alias must be 1–32 characters"));
    }
    Ok(Some(alias))
}

async fn assert_alias_available(
    state: &AppState,
    org_id: &str,
    alias: &str,
    exclude: Option<&str>,
) -> Result<(), ApiError> {
    let adapted = state.db.sql(
        "SELECT 1 FROM org_members WHERE org_id=? AND seat_status='active' AND lower(alias)=lower(?)",
    );
    let mut query = sqlx::query(&adapted).bind(org_id).bind(alias);
    if let Some(exclude) = exclude {
        query = query.bind(exclude);
    }
    if query.fetch_optional(&state.db.pool).await?.is_some() {
        return Err(ApiError::conflict(
            json!({"error":"alias_taken","message":"that org alias is already in use"}),
        ));
    }
    Ok(())
}

pub async fn api_add_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
    Json(body): Json<AddMemberBody>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    assert_org_admin(&state, &org_id, &actor.principal_id).await?;
    if !matches!(body.role.as_str(), "admin" | "member") {
        return Err(ApiError::bad_request("invalid role"));
    }
    let target = resolve_principal(
        &state,
        body.principal_id.as_deref(),
        body.username.as_deref(),
        body.display_name.as_deref(),
    )
    .await?;
    let alias = normalize_alias(body.alias.as_deref(), false)?;
    if let Some(alias) = &alias {
        assert_alias_available(&state, &org_id, alias, Some(&target)).await?;
    }
    crate::billing::admit_org_member(
        &state,
        &org_id,
        &target,
        &body.role,
        alias.as_deref(),
        None,
    )
    .await?;
    let member = org_member(&state, &org_id, &target).await?.unwrap_or_else(|| json!({}));
    Ok((
        StatusCode::CREATED,
        Json(public_member(member, display_name(&state, &target).await)),
    )
        .into_response())
}

#[derive(Deserialize)]
pub struct PatchMemberBody {
    role: Option<String>,
    alias: Option<String>,
    #[serde(default)]
    alias_provided: bool,
}

pub async fn api_patch_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((org_id, principal_id)): Path<(String, String)>,
    Json(body): Json<PatchMemberBody>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    assert_org_admin(&state, &org_id, &actor.principal_id).await?;
    assert_org_active(&state, &org_id, &principal_id).await?;
    if body.role.is_none() && !body.alias_provided && body.alias.is_none() {
        return Err(ApiError::bad_request("role or alias required"));
    }
    if let Some(role) = &body.role {
        if !matches!(role.as_str(), "admin" | "member") {
            return Err(ApiError::bad_request("invalid role"));
        }
        if role != "admin" {
            assert_not_last_admin(&state, &org_id, &principal_id).await?;
        }
        sqlx::query(&state.db.sql("UPDATE org_members SET role=? WHERE org_id=? AND principal_id=?"))
            .bind(role)
            .bind(&org_id)
            .bind(&principal_id)
            .execute(&state.db.pool)
            .await?;
    }
    if body.alias_provided || body.alias.is_some() {
        let alias = normalize_alias(body.alias.as_deref(), true)?;
        if let Some(alias) = &alias {
            assert_alias_available(&state, &org_id, alias, Some(&principal_id)).await?;
        }
        sqlx::query(&state.db.sql("UPDATE org_members SET alias=? WHERE org_id=? AND principal_id=?"))
            .bind(alias)
            .bind(&org_id)
            .bind(&principal_id)
            .execute(&state.db.pool)
            .await?;
    }
    let member = org_member(&state, &org_id, &principal_id).await?.unwrap_or_else(|| json!({}));
    Ok(Json(public_member(member, display_name(&state, &principal_id).await)))
}

pub async fn api_remove_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((org_id, principal_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    assert_org_admin(&state, &org_id, &actor.principal_id).await?;
    assert_org_active(&state, &org_id, &principal_id).await?;
    assert_not_last_admin(&state, &org_id, &principal_id).await?;
    sqlx::query(&state.db.sql(
        "UPDATE org_members SET seat_status='removed' WHERE org_id=? AND principal_id=?",
    ))
    .bind(&org_id)
    .bind(&principal_id)
    .execute(&state.db.pool)
    .await?;
    Ok(Json(json!({"deleted": true, "org_id": org_id, "principal_id": principal_id})))
}

#[derive(Deserialize)]
pub struct CreateLibraryBody {
    name: String,
    #[serde(default = "private_visibility")]
    visibility: String,
    #[serde(default)]
    confirm_org_visibility: bool,
    #[serde(default = "default_buffer")]
    write_buffer_hours: i64,
}

fn private_visibility() -> String {
    "private".to_owned()
}
fn default_buffer() -> i64 {
    24
}

pub async fn api_create_org_library(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
    Json(body): Json<CreateLibraryBody>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    assert_org_admin(&state, &org_id, &actor.principal_id).await?;
    let name = body.name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.chars().count() < 2 || name.chars().count() > 120 {
        return Err(ApiError::bad_request("library name must be 2–120 characters"));
    }
    if !matches!(body.visibility.as_str(), "private" | "org") {
        return Err(ApiError::bad_request("invalid visibility"));
    }
    if body.visibility == "org" && !body.confirm_org_visibility {
        return Err(ApiError::bad_request(
            "confirm_org_visibility is required for org-visible libraries",
        ));
    }
    if !(0..=168).contains(&body.write_buffer_hours) {
        return Err(ApiError::bad_request("write_buffer_hours must be 0–168"));
    }
    let library_id = repo::new_id("lib");
    sqlx::query(&state.db.sql(
        "INSERT INTO libraries(id,org_id,name,visibility,kind,owner_principal_id,write_buffer_hours)
         VALUES (?,?,?,?,'custom',NULL,?)",
    ))
    .bind(&library_id)
    .bind(&org_id)
    .bind(&name)
    .bind(&body.visibility)
    .bind(body.write_buffer_hours)
    .execute(&state.db.pool)
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": library_id,
            "library_id": library_id,
            "name": name,
            "visibility": body.visibility,
            "kind": "custom",
            "org_id": org_id,
            "write_buffer_hours": body.write_buffer_hours,
        })),
    )
        .into_response())
}

// ---------------------------------------------------------------- invites API

fn mint_invite_token() -> String {
    format!("ma3inv_{}", uuid::Uuid::new_v4().simple())
}

fn hash_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[derive(Deserialize)]
pub struct CreateInviteBody {
    #[serde(default = "member_role")]
    role: String,
    #[serde(default = "one")]
    max_uses: i64,
    #[serde(default = "default_expiry")]
    expires_in_hours: Option<i64>,
    member_alias: Option<String>,
}
fn one() -> i64 {
    1
}
fn default_expiry() -> Option<i64> {
    Some(168)
}

fn public_invite(row: &Value, org_name: Option<String>) -> Value {
    let max_uses = row["max_uses"].as_i64().unwrap_or(1);
    let uses = row["uses_count"].as_i64().unwrap_or(0);
    let revoked = !row["revoked_at"].is_null();
    let expired = row["expires_at"]
        .as_str()
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|expiry| expiry.with_timezone(&Utc) <= Utc::now())
        .unwrap_or(false);
    let remaining = if revoked || expired {
        0
    } else {
        (max_uses - uses).max(0)
    };
    let status = if revoked {
        "revoked"
    } else if expired {
        "expired"
    } else if remaining == 0 {
        "exhausted"
    } else {
        "active"
    };
    json!({
        "invite_id": row["id"],
        "org_id": row["org_id"],
        "org_name": org_name,
        "role": row["role"],
        "member_alias": row["member_alias"],
        "max_uses": max_uses,
        "uses_count": uses,
        "remaining_uses": remaining,
        "created_by": row["created_by"],
        "created_at": row["created_at"],
        "expires_at": row["expires_at"],
        "revoked_at": row["revoked_at"],
        "status": status,
    })
}

fn base_url(state: &AppState, headers: &HeaderMap) -> String {
    state
        .config
        .public_base_url
        .as_ref()
        .map(|url| url.as_str().trim_end_matches('/').to_owned())
        .or_else(|| {
            headers
                .get(axum::http::header::HOST)
                .and_then(|host| host.to_str().ok())
                .map(|host| format!("http://{host}"))
        })
        .unwrap_or_default()
}

pub async fn api_create_invite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
    Json(body): Json<CreateInviteBody>,
) -> Result<Response, ApiError> {
    let payload = create_invite_payload(&state, &headers, &org_id, body).await?;
    Ok((StatusCode::CREATED, Json(payload)).into_response())
}

async fn invite_row(state: &AppState, invite_id: &str) -> Result<Option<Value>, ApiError> {
    let row = sqlx::query(&state.db.sql(
        "SELECT id,org_id,role,member_alias,max_uses,uses_count,created_by,created_at,expires_at,revoked_at
         FROM org_invites WHERE id=?",
    ))
    .bind(invite_id)
    .fetch_optional(&state.db.pool)
    .await?;
    Ok(row.map(|row| {
        json!({
            "id": row.try_get::<String,_>("id").unwrap_or_default(),
            "org_id": row.try_get::<String,_>("org_id").unwrap_or_default(),
            "role": row.try_get::<String,_>("role").unwrap_or_default(),
            "member_alias": row.try_get::<Option<String>,_>("member_alias").ok().flatten(),
            "max_uses": row.try_get::<i64,_>("max_uses").unwrap_or(1),
            "uses_count": row.try_get::<i64,_>("uses_count").unwrap_or(0),
            "created_by": row.try_get::<String,_>("created_by").unwrap_or_default(),
            "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
            "expires_at": row.try_get::<Option<String>,_>("expires_at").ok().flatten(),
            "revoked_at": row.try_get::<Option<String>,_>("revoked_at").ok().flatten(),
        })
    }))
}

pub async fn api_list_invites(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_org_admin(&state, &org_id, &actor.principal_id).await?;
    let org = org_row(&state, &org_id).await.unwrap_or(None);
    let org_name = org.as_ref().and_then(|o| o["name"].as_str()).map(str::to_owned);
    let rows = sqlx::query(&state.db.sql(
        "SELECT id,org_id,role,member_alias,max_uses,uses_count,created_by,created_at,expires_at,revoked_at
         FROM org_invites WHERE org_id=? ORDER BY created_at DESC",
    ))
    .bind(&org_id)
    .fetch_all(&state.db.pool)
    .await?;
    let invites: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let value = json!({
                "id": row.try_get::<String,_>("id").unwrap_or_default(),
                "org_id": row.try_get::<String,_>("org_id").unwrap_or_default(),
                "role": row.try_get::<String,_>("role").unwrap_or_default(),
                "member_alias": row.try_get::<Option<String>,_>("member_alias").ok().flatten(),
                "max_uses": row.try_get::<i64,_>("max_uses").unwrap_or(1),
                "uses_count": row.try_get::<i64,_>("uses_count").unwrap_or(0),
                "created_by": row.try_get::<String,_>("created_by").unwrap_or_default(),
                "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
                "expires_at": row.try_get::<Option<String>,_>("expires_at").ok().flatten(),
                "revoked_at": row.try_get::<Option<String>,_>("revoked_at").ok().flatten(),
            });
            public_invite(&value, org_name.clone())
        })
        .collect();
    Ok(Json(json!({"org_id": org_id, "invites": invites})))
}

pub async fn api_revoke_invite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((org_id, invite_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    assert_org_admin(&state, &org_id, &actor.principal_id).await?;
    let row = invite_row(&state, &invite_id)
        .await?
        .filter(|row| row["org_id"] == org_id)
        .ok_or_else(|| ApiError::not_found("invite not found"))?;
    sqlx::query(&state.db.sql("UPDATE org_invites SET revoked_at=? WHERE id=?"))
        .bind(now())
        .bind(&invite_id)
        .execute(&state.db.pool)
        .await?;
    let updated = invite_row(&state, &invite_id).await?.unwrap_or(row);
    let org = org_row(&state, &org_id).await.unwrap_or(None);
    Ok(Json(public_invite(
        &updated,
        org.as_ref().and_then(|o| o["name"].as_str()).map(str::to_owned),
    )))
}

async fn invite_by_token(state: &AppState, token: &str) -> Result<Option<Value>, ApiError> {
    if !token.starts_with("ma3inv_") {
        return Err(ApiError::bad_request("invalid invite token"));
    }
    let row = sqlx::query(&state.db.sql(
        "SELECT id,org_id,role,member_alias,max_uses,uses_count,created_by,created_at,expires_at,revoked_at
         FROM org_invites WHERE token_hash=?",
    ))
    .bind(hash_token(token))
    .fetch_optional(&state.db.pool)
    .await?;
    Ok(row.map(|row| {
        json!({
            "id": row.try_get::<String,_>("id").unwrap_or_default(),
            "org_id": row.try_get::<String,_>("org_id").unwrap_or_default(),
            "role": row.try_get::<String,_>("role").unwrap_or_default(),
            "member_alias": row.try_get::<Option<String>,_>("member_alias").ok().flatten(),
            "max_uses": row.try_get::<i64,_>("max_uses").unwrap_or(1),
            "uses_count": row.try_get::<i64,_>("uses_count").unwrap_or(0),
            "created_by": row.try_get::<String,_>("created_by").unwrap_or_default(),
            "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
            "expires_at": row.try_get::<Option<String>,_>("expires_at").ok().flatten(),
            "revoked_at": row.try_get::<Option<String>,_>("revoked_at").ok().flatten(),
        })
    }))
}

pub async fn api_preview_invite(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let token = params
        .get("token")
        .map(String::as_str)
        .filter(|token| token.len() >= 8)
        .ok_or_else(|| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "token is required"))?;
    let row = invite_by_token(&state, token)
        .await?
        .ok_or_else(|| ApiError::not_found("invite not found"))?;
    let org = org_row(&state, row["org_id"].as_str().unwrap_or_default()).await?;
    let payload = public_invite(
        &row,
        org.as_ref().and_then(|o| o["name"].as_str()).map(str::to_owned),
    );
    if payload["status"] != "active" {
        return Err(ApiError::new(
            StatusCode::GONE,
            format!("invite is {}", payload["status"].as_str().unwrap_or("inactive")),
        ));
    }
    Ok(Json(json!({
        "org_id": payload["org_id"],
        "org_name": payload["org_name"],
        "role": payload["role"],
        "member_alias": payload["member_alias"],
        "expires_at": payload["expires_at"],
        "remaining_uses": payload["remaining_uses"],
        "status": payload["status"],
    })))
}

#[derive(Deserialize)]
pub struct RedeemBody {
    token: String,
}

pub async fn api_redeem_invite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<RedeemBody>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    let row = invite_by_token(&state, &body.token)
        .await?
        .ok_or_else(|| ApiError::not_found("invite not found"))?;
    let org_id = row["org_id"].as_str().unwrap_or_default().to_owned();
    let role = row["role"].as_str().unwrap_or("member").to_owned();
    let alias = row["member_alias"].as_str().map(str::to_owned);
    let existing = org_member(&state, &org_id, &actor.principal_id).await?;
    if existing.as_ref().is_some_and(|m| m["seat_status"] == "active") {
        let org = org_row(&state, &org_id).await?.unwrap_or_else(|| json!({}));
        return Ok(Json(json!({
            "org_id": org_id,
            "org_name": org["name"],
            "role": existing.as_ref().and_then(|m| m["role"].as_str()).map(str::to_owned),
            "already_member": true,
        })));
    }
    let payload = public_invite(&row, None);
    if payload["status"] != "active" {
        return Err(ApiError::new(
            StatusCode::GONE,
            format!("invite is {}", payload["status"].as_str().unwrap_or("inactive")),
        ));
    }
    crate::billing::admit_org_member(
        &state,
        &org_id,
        &actor.principal_id,
        &role,
        alias.as_deref(),
        row["id"].as_str(),
    )
    .await?;
    let org = org_row(&state, &org_id).await?.unwrap_or_else(|| json!({}));
    Ok(Json(json!({
        "org_id": org_id,
        "org_name": org["name"],
        "role": role,
        "member_alias": alias,
    })))
}

// ------------------------------------------------------------- local users

async fn public_local_account(state: &AppState, account: &Value) -> Value {
    let username = account["username"].as_str().unwrap_or_default();
    let pid = account["principal_id"].as_str().unwrap_or_default();
    let env_admin = state.config.auth_admin_users.iter().any(|a| a == username);
    let db_admin = account["is_admin"].as_bool().unwrap_or(false);
    let (is_admin, source) = if db_admin && env_admin {
        (true, "both")
    } else if db_admin {
        (true, "database")
    } else if env_admin {
        (true, "env")
    } else {
        (false, "none")
    };
    let name = display_name(state, pid)
        .await
        .unwrap_or_else(|| username.to_owned());
    json!({
        "username": username,
        "principal_id": pid,
        "display_name": name,
        "is_admin": is_admin,
        "admin_source": source,
        "created_at": account["created_at"],
    })
}

async fn require_local_admin(state: &AppState, headers: &HeaderMap) -> Result<Actor, ApiError> {
    if !state.config.local_auth_enabled() {
        return Err(ApiError::service_unavailable("local auth is not enabled"));
    }
    let actor = require_actor(state, headers).await?;
    if !actor.is_admin {
        return Err(ApiError::forbidden("local admin access required"));
    }
    Ok(actor)
}

pub async fn api_list_local_users(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    require_local_admin(&state, &headers).await?;
    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(200)
        .clamp(1, 500);
    let accounts = repo::list_local_accounts(&state.db, limit).await?;
    let mut users = Vec::new();
    for account in accounts {
        users.push(public_local_account(&state, &account).await);
    }
    Ok(Json(json!({"users": users})))
}

#[derive(Deserialize)]
pub struct PatchLocalUserBody {
    is_admin: bool,
}

pub async fn api_patch_local_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(username): Path<String>,
    Json(body): Json<PatchLocalUserBody>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_local_admin(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    let username = auth::normalize_username(&username);
    let Some(account) = repo::get_local_account(&state.db, &username).await? else {
        return Err(ApiError::not_found("user not found"));
    };
    let env_admin = state.config.auth_admin_users.iter().any(|a| a == &username);
    if !body.is_admin && env_admin {
        return Err(ApiError::conflict(
            "administrator is configured by MA3_AUTH_ADMIN_USERS",
        ));
    }
    if !body.is_admin && account["is_admin"].as_bool().unwrap_or(false) {
        let admins: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM local_accounts WHERE is_admin=1")
            .fetch_one(&state.db.pool)
            .await?;
        if admins <= 1 {
            return Err(ApiError::conflict("cannot remove the last local admin"));
        }
    }
    repo::set_local_admin(&state.db, &username, body.is_admin).await?;
    let account = repo::get_local_account(&state.db, &username)
        .await?
        .ok_or_else(|| ApiError::not_found("user not found"))?;
    Ok(Json(public_local_account(&state, &account).await))
}

// --------------------------------------------------------------- admin API

async fn require_product_admin(state: &AppState, headers: &HeaderMap) -> Result<Actor, ApiError> {
    require_admin(state, headers).await
}

pub async fn api_observatory_stats(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_product_admin(&state, &headers).await?;
    Ok(Json(system_stats(&state).await?))
}

async fn billing_overview_rows(state: &AppState) -> Result<Value, ApiError> {
    let accounts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM billing_accounts")
        .fetch_one(&state.db.pool).await.unwrap_or(0);
    let plans = sqlx::query("SELECT plan_code,COUNT(*) AS c FROM billing_accounts GROUP BY plan_code")
        .fetch_all(&state.db.pool).await.unwrap_or_default();
    let by_plan: Vec<Value> = plans
        .into_iter()
        .map(|row| json!({"plan_code": row.try_get::<String,_>("plan_code").unwrap_or_default(), "accounts": row.try_get::<i64,_>("c").unwrap_or(0)}))
        .collect();
    let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM billing_events")
        .fetch_one(&state.db.pool).await.unwrap_or(0);
    Ok(json!({"billing_accounts": accounts, "by_plan": by_plan, "billing_events": events}))
}

pub async fn api_billing_overview(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_product_admin(&state, &headers).await?;
    Ok(Json(billing_overview_rows(&state).await?))
}

pub async fn api_admin_users(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    require_product_admin(&state, &headers).await?;
    let q = params.get("q").cloned().unwrap_or_default();
    let paid_only = params.get("paid_only").map(|v| v == "true").unwrap_or(false);
    let limit = params.get("limit").and_then(|v| v.parse::<i64>().ok()).unwrap_or(100).clamp(1, 500);
    let offset = params.get("offset").and_then(|v| v.parse::<i64>().ok()).unwrap_or(0).max(0);
    let filter = if q.trim().is_empty() { "%".to_owned() } else { format!("%{}%", q.trim()) };
    let rows = sqlx::query(&state.db.sql(
        "SELECT p.id AS principal_id,p.display_name,p.plan_code,
                (SELECT COUNT(*) FROM api_keys k WHERE k.principal_id=p.id AND k.revoked_at IS NULL) AS keys
         FROM principals p WHERE p.kind='user' AND (p.id LIKE ? OR p.display_name LIKE ?)
         ORDER BY p.created_at DESC LIMIT ? OFFSET ?",
    ))
    .bind(&filter).bind(&filter).bind(limit).bind(offset)
    .fetch_all(&state.db.pool).await?;
    let mut users = Vec::new();
    for row in rows {
        let principal_id: String = row.try_get("principal_id")?;
        let plan = row.try_get::<String,_>("plan_code").unwrap_or_else(|_| "free".to_owned());
        if paid_only && plan != "pro" {
            continue;
        }
        users.push(json!({
            "principal_id": principal_id,
            "display_name": row.try_get::<String,_>("display_name").unwrap_or_default(),
            "plan_code": plan,
            "active_keys": row.try_get::<i64,_>("keys").unwrap_or(0),
        }));
    }
    let total = users.len();
    Ok(Json(json!({"total": total, "users": users, "limit": limit, "offset": offset})))
}

#[derive(Deserialize)]
pub struct PatchUserPlanBody {
    paid: bool,
}

pub async fn api_patch_user_plan(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(principal_id): Path<String>,
    Json(body): Json<PatchUserPlanBody>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_product_admin(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    let exists: Option<String> =
        sqlx::query_scalar(&state.db.sql("SELECT id FROM principals WHERE id=?"))
            .bind(&principal_id).fetch_optional(&state.db.pool).await?;
    if exists.is_none() {
        return Err(ApiError::not_found(format!("principal not found: {principal_id}")));
    }
    let code = if body.paid { "pro" } else { "free" };
    sqlx::query(&state.db.sql("UPDATE principals SET plan_code=? WHERE id=?"))
        .bind(code).bind(&principal_id).execute(&state.db.pool).await?;
    let org_id = repo::personal_org_id(&principal_id);
    if org_row(&state, &org_id).await?.is_some() {
        let ba = repo::ensure_org_billing_account(&state.db, &org_id, code).await?;
        sqlx::query(&state.db.sql("UPDATE billing_accounts SET plan_code=? WHERE id=?"))
            .bind(code).bind(&ba).execute(&state.db.pool).await?;
    }
    Ok(Json(json!({"principal_id": principal_id, "plan_code": code, "paid": body.paid, "effective_paid": body.paid})))
}

async fn billing_account(state: &AppState, ba_id: &str) -> Result<Option<Value>, ApiError> {
    let row = sqlx::query(&state.db.sql(
        "SELECT id,owner_type,owner_id,plan_code,status,current_period_start,current_period_end,
                provider,provider_customer_id,provider_subscription_id,created_at
         FROM billing_accounts WHERE id=?",
    ))
    .bind(ba_id).fetch_optional(&state.db.pool).await?;
    Ok(row.map(|row| json!({
        "id": row.try_get::<String,_>("id").unwrap_or_default(),
        "owner_type": row.try_get::<String,_>("owner_type").unwrap_or_default(),
        "owner_id": row.try_get::<String,_>("owner_id").unwrap_or_default(),
        "plan_code": row.try_get::<String,_>("plan_code").unwrap_or_default(),
        "status": row.try_get::<String,_>("status").unwrap_or_default(),
        "current_period_start": row.try_get::<String,_>("current_period_start").unwrap_or_default(),
        "current_period_end": row.try_get::<String,_>("current_period_end").unwrap_or_default(),
        "provider": row.try_get::<Option<String>,_>("provider").ok().flatten(),
        "provider_customer_id": row.try_get::<Option<String>,_>("provider_customer_id").ok().flatten(),
        "provider_subscription_id": row.try_get::<Option<String>,_>("provider_subscription_id").ok().flatten(),
        "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
    })))
}

pub async fn api_billing_account_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(ba_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require_product_admin(&state, &headers).await?;
    billing_account(&state, &ba_id).await?
        .map(Json)
        .ok_or_else(|| ApiError::not_found(json!({"error":"billing_account_not_found"})))
}

#[derive(Deserialize)]
pub struct PatchBaBody {
    plan_code: Option<String>,
    status: Option<String>,
}

pub async fn api_patch_billing_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(ba_id): Path<String>,
    Json(body): Json<PatchBaBody>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_product_admin(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    if body.plan_code.is_none() && body.status.is_none() {
        return Err(ApiError::bad_request("plan_code or status required"));
    }
    let account = billing_account(&state, &ba_id).await?
        .ok_or_else(|| ApiError::not_found(json!({"error":"billing_account_not_found"})))?;
    if let Some(plan) = &body.plan_code {
        let exists: Option<i64> = sqlx::query_scalar(&state.db.sql("SELECT 1 FROM plans WHERE code=?"))
            .bind(plan)
            .fetch_optional(&state.db.pool)
            .await?;
        if exists.is_none() {
            return Err(ApiError::bad_request("unknown plan_code"));
        }
        sqlx::query(&state.db.sql("UPDATE billing_accounts SET plan_code=? WHERE id=?"))
            .bind(plan).bind(&ba_id).execute(&state.db.pool).await?;
        if account["owner_type"].as_str() == Some("org") {
            let org_id = account["owner_id"].as_str().unwrap_or_default();
            if let Some(org) = org_row(&state, org_id).await? {
                if org["kind"] == "personal" {
                    if let Some(owner) = org["owner_principal_id"].as_str() {
                        sqlx::query(&state.db.sql("UPDATE principals SET plan_code=? WHERE id=?"))
                            .bind(plan)
                            .bind(owner)
                            .execute(&state.db.pool)
                            .await?;
                    }
                }
            }
        }
    }
    if let Some(status) = &body.status {
        if !matches!(status.as_str(), "active" | "past_due" | "canceled" | "trialing" | "incomplete") {
            return Err(ApiError::bad_request("unknown status"));
        }
        sqlx::query(&state.db.sql("UPDATE billing_accounts SET status=? WHERE id=?"))
            .bind(status).bind(&ba_id).execute(&state.db.pool).await?;
    }
    sqlx::query(&state.db.sql(
        "INSERT INTO billing_events(id,type,billing_account_id,payload_json,created_at)
         VALUES (?,'admin_plan_change',?,?,?)",
    ))
    .bind(repo::new_id("be"))
    .bind(&ba_id)
    .bind(json!({
        "actor_principal_id": actor.principal_id,
        "plan_code": body.plan_code,
        "status": body.status,
    }).to_string())
    .bind(now())
    .execute(&state.db.pool).await?;
    Ok(Json(billing_account(&state, &ba_id).await?.unwrap_or_else(|| json!({}))))
}

#[derive(Deserialize)]
pub struct QuotaOverrideBody {
    value: i64,
    reason: Option<String>,
    expires_at: Option<String>,
}

pub async fn api_put_billing_override(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((ba_id, quota_key)): Path<(String, String)>,
    Json(body): Json<QuotaOverrideBody>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_product_admin(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    if billing_account(&state, &ba_id).await?.is_none() {
        return Err(ApiError::not_found(json!({"error":"billing_account_not_found"})));
    }
    sqlx::query(&state.db.sql(
        "INSERT INTO quota_overrides(billing_account_id,quota_key,value,reason,expires_at)
         VALUES (?,?,?,?,?) ON CONFLICT(billing_account_id,quota_key) DO UPDATE SET
           value=excluded.value, reason=excluded.reason, expires_at=excluded.expires_at",
    ))
    .bind(&ba_id).bind(&quota_key).bind(body.value).bind(&body.reason).bind(&body.expires_at)
    .execute(&state.db.pool).await?;
    Ok(Json(json!({
        "billing_account_id": ba_id,
        "quota_key": quota_key,
        "value": body.value,
        "reason": body.reason,
        "expires_at": body.expires_at,
    })))
}

pub async fn api_delete_billing_override(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((ba_id, quota_key)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_product_admin(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    if billing_account(&state, &ba_id).await?.is_none() {
        return Err(ApiError::not_found(json!({"error":"billing_account_not_found"})));
    }
    sqlx::query(&state.db.sql("DELETE FROM quota_overrides WHERE billing_account_id=? AND quota_key=?"))
        .bind(&ba_id).bind(&quota_key).execute(&state.db.pool).await?;
    Ok(Json(json!({"ok": true})))
}

pub async fn api_admin_orgs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    require_product_admin(&state, &headers).await?;
    let limit = params.get("limit").and_then(|v| v.parse::<i64>().ok()).unwrap_or(200).clamp(1, 500);
    let rows = sqlx::query(&state.db.sql(
        "SELECT id,name,kind,owner_principal_id,billing_account_id FROM organizations ORDER BY name LIMIT ?",
    ))
    .bind(limit).fetch_all(&state.db.pool).await?;
    let orgs: Vec<Value> = rows.into_iter().map(|row| json!({
        "id": row.try_get::<String,_>("id").unwrap_or_default(),
        "name": row.try_get::<String,_>("name").unwrap_or_default(),
        "kind": row.try_get::<String,_>("kind").unwrap_or_default(),
        "owner_principal_id": row.try_get::<Option<String>,_>("owner_principal_id").ok().flatten(),
        "billing_account_id": row.try_get::<Option<String>,_>("billing_account_id").ok().flatten(),
    })).collect();
    Ok(Json(json!({"orgs": orgs, "limit": limit})))
}

// ---------------------------------------------------------------- billing API

pub async fn billing_summary(state: &AppState, ba_id: &str) -> Result<Value, ApiError> {
    crate::billing::billing_summary(state, ba_id).await
}

async fn personal_billing_account(state: &AppState, actor: &Actor) -> Result<String, ApiError> {
    repo::ensure_personal_org(&state.db, &actor.principal_id, &actor.display_name).await?;
    let org_id = repo::personal_org_id(&actor.principal_id);
    repo::ensure_org_billing_account(&state.db, &org_id, "free").await.map_err(ApiError::from)
}

pub async fn api_me_billing(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    let ba = personal_billing_account(&state, &actor).await?;
    Ok(Json(billing_summary(&state, &ba).await?))
}

pub async fn api_org_billing(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_org_admin(&state, &org_id, &actor.principal_id).await?;
    let org = org_row(&state, &org_id).await?
        .ok_or_else(|| ApiError::not_found("organization not found"))?;
    let ba = org["billing_account_id"].as_str()
        .filter(|id| id.starts_with("ba_"))
        .map(str::to_owned)
        .unwrap_or(repo::ensure_org_billing_account(&state.db, &org_id, if org["kind"] == "team" { "team_stub" } else { "free" }).await?);
    Ok(Json(billing_summary(&state, &ba).await?))
}

// --------------------------------------------------------------- stripe hooks

const STRIPE_WEBHOOK_TOLERANCE_SECONDS: i64 = 300;
const STRIPE_WEBHOOK_MAX_BODY_BYTES: usize = 1024 * 1024;

fn is_unique_violation(error: &sqlx::Error) -> bool {
    if let Some(database_error) = error.as_database_error() {
        if database_error.is_unique_violation() {
            return true;
        }
        let code = database_error.code().unwrap_or_default();
        if code == "23505" || code == "2067" {
            return true;
        }
        let message = database_error.message().to_ascii_lowercase();
        if message.contains("unique") || message.contains("duplicate") {
            return true;
        }
    }
    let text = error.to_string().to_ascii_lowercase();
    text.contains("unique") || text.contains("duplicate")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BillingPayloadKind {
    Text,
    Jsonb,
    Bytea,
}

async fn billing_payload_kind(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
) -> Result<BillingPayloadKind, ApiError> {
    if state.config.database_backend() == "sqlite" {
        return Ok(BillingPayloadKind::Text);
    }
    let data_type: Option<String> = sqlx::query(
        "SELECT data_type FROM information_schema.columns WHERE table_name='billing_events' AND column_name='payload_json' LIMIT 1",
    )
    .fetch_optional(&mut **tx)
    .await?
    .and_then(|row| row.try_get::<String, _>("data_type").ok());
    Ok(match data_type.as_deref() {
        Some("jsonb") | Some("json") => BillingPayloadKind::Jsonb,
        Some("bytea") => BillingPayloadKind::Bytea,
        _ => BillingPayloadKind::Text,
    })
}

#[allow(clippy::too_many_arguments)]
async fn insert_billing_event_tx(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    id: &str,
    provider: Option<&str>,
    provider_event_id: Option<&str>,
    event_type: &str,
    ba_id: Option<&str>,
    payload: &str,
    stamp: &str,
) -> Result<bool, ApiError> {
    let kind = billing_payload_kind(state, tx).await?;
    let payload_expr = if kind == BillingPayloadKind::Jsonb {
        "CAST(? AS JSONB)"
    } else {
        "?"
    };
    let sql = format!(
        "INSERT INTO billing_events(id,provider,provider_event_id,type,billing_account_id,payload_json,processed_at,created_at)
         VALUES (?,?,?,?,?,{payload_expr},?,?)"
    );
    let adapted = state.db.sql(&sql);
    let query = sqlx::query(&adapted)
        .bind(id)
        .bind(provider)
        .bind(provider_event_id)
        .bind(event_type)
        .bind(ba_id);
    let result = match kind {
        BillingPayloadKind::Bytea => {
            query
                .bind(payload.as_bytes().to_vec())
                .bind(stamp)
                .bind(stamp)
                .execute(&mut **tx)
                .await
        }
        _ => query
            .bind(payload)
            .bind(stamp)
            .bind(stamp)
            .execute(&mut **tx)
            .await,
    };
    match result {
        Ok(_) => Ok(true),
        Err(error) if is_unique_violation(&error) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

async fn ba_by_subscription(
    state: &AppState,
    subscription_id: &str,
) -> Result<Option<Value>, ApiError> {
    if subscription_id.is_empty() {
        return Ok(None);
    }
    let row = sqlx::query(&state.db.sql(
        "SELECT id,provider_customer_id FROM billing_accounts WHERE provider_subscription_id=?",
    ))
    .bind(subscription_id)
    .fetch_optional(&state.db.pool)
    .await?;
    Ok(row.map(|row| {
        json!({
            "id": row.try_get::<String,_>("id").unwrap_or_default(),
            "provider_customer_id": row
                .try_get::<Option<String>,_>("provider_customer_id")
                .ok()
                .flatten(),
        })
    }))
}

async fn set_billing_account_plan_tx(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    ba_id: &str,
    plan_code: Option<&str>,
    status: Option<&str>,
    actor_principal_id: Option<&str>,
) -> Result<bool, ApiError> {
    let result = sqlx::query(&state.db.sql(
        "UPDATE billing_accounts SET plan_code=COALESCE(?,plan_code),status=COALESCE(?,status) WHERE id=?",
    ))
    .bind(plan_code)
    .bind(status)
    .bind(ba_id)
    .execute(&mut **tx)
    .await?;
    if result.rows_affected() == 0 {
        return Ok(false);
    }
    let row = sqlx::query(&state.db.sql(
        "SELECT owner_type,owner_id,plan_code FROM billing_accounts WHERE id=?",
    ))
    .bind(ba_id)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(row) = row {
        let owner_type: String = row.try_get("owner_type").unwrap_or_default();
        let owner_id: String = row.try_get("owner_id").unwrap_or_default();
        let plan: String = row.try_get("plan_code").unwrap_or_default();
        if owner_type == "org" {
            let org = sqlx::query(&state.db.sql(
                "SELECT kind,owner_principal_id FROM organizations WHERE id=?",
            ))
            .bind(&owner_id)
            .fetch_optional(&mut **tx)
            .await?;
            if let Some(org) = org {
                let kind: String = org.try_get("kind").unwrap_or_default();
                let owner: Option<String> = org.try_get("owner_principal_id").ok().flatten();
                if kind == "personal" {
                    if let Some(owner) = owner.filter(|value| !value.is_empty()) {
                        sqlx::query(&state.db.sql(
                            "UPDATE principals SET plan_code=? WHERE id=?",
                        ))
                        .bind(&plan)
                        .bind(&owner)
                        .execute(&mut **tx)
                        .await?;
                    }
                }
            }
        }
    }
    let stamp = now();
    insert_billing_event_tx(
        state,
        tx,
        &repo::new_id("be"),
        None,
        None,
        "admin_plan_change",
        Some(ba_id),
        &json!({"actor_principal_id": actor_principal_id}).to_string(),
        &stamp,
    )
    .await?;
    Ok(true)
}

pub async fn stripe_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<Value>, ApiError> {
    if state.config.billing_provider != "stripe" {
        return Err(ApiError::not_found("not found"));
    }
    if body.len() > STRIPE_WEBHOOK_MAX_BODY_BYTES {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "payload too large"));
    }
    if state.config.stripe_webhook_secret.is_empty() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "stripe webhook secret missing",
        ));
    }
    let signature = headers
        .get("stripe-signature")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| ApiError::bad_request("invalid stripe signature"))?;
    let mut timestamp: Option<i64> = None;
    let mut signatures: Vec<&str> = Vec::new();
    for part in signature.split(',') {
        if let Some(value) = part.strip_prefix("t=") {
            timestamp = value.trim().parse::<i64>().ok();
        } else if let Some(value) = part.strip_prefix("v1=") {
            signatures.push(value.trim());
        }
    }
    let Some(timestamp) = timestamp else {
        return Err(ApiError::bad_request("invalid stripe signature"));
    };
    if (Utc::now().timestamp() - timestamp).abs() > STRIPE_WEBHOOK_TOLERANCE_SECONDS {
        return Err(ApiError::bad_request("invalid stripe signature"));
    }
    if signatures.is_empty() {
        return Err(ApiError::bad_request("invalid stripe signature"));
    }
    use hmac::Mac;
    let mut mac = <hmac::Hmac<Sha256> as Mac>::new_from_slice(
        state.config.stripe_webhook_secret.as_bytes(),
    )
    .map_err(|_| ApiError::internal("invalid webhook secret"))?;
    mac.update(format!("{timestamp}.").as_bytes());
    mac.update(&body);
    let mut verified = false;
    for candidate in signatures {
        if let Ok(decoded) = hex::decode(candidate) {
            if mac.clone().verify_slice(&decoded).is_ok() {
                verified = true;
                break;
            }
        }
    }
    if !verified {
        return Err(ApiError::bad_request("invalid stripe signature"));
    }
    let value: Value = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("invalid stripe payload"))?;
    let event_id = value
        .get("id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::bad_request("invalid stripe event"))?
        .to_owned();
    let event_type = value
        .get("type")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::bad_request("invalid stripe event"))?
        .to_owned();
    let data_object = value
        .get("data")
        .and_then(|data| data.get("object"))
        .and_then(Value::as_object)
        .ok_or_else(|| ApiError::bad_request("invalid stripe event"))?
        .clone();

    let mut ba_hint: Option<String> = None;
    let mut deleted_customer: Option<String> = None;
    match event_type.as_str() {
        "checkout.session.completed" => {
            ba_hint = data_object
                .get("metadata")
                .and_then(|metadata| metadata.get("billing_account_id"))
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    data_object
                        .get("client_reference_id")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned)
                });
        }
        "invoice.payment_failed" | "invoice.paid" => {
            let subscription_id = data_object
                .get("subscription")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(account) = ba_by_subscription(&state, subscription_id).await? {
                ba_hint = account["id"].as_str().map(str::to_owned);
            }
        }
        "customer.subscription.deleted" => {
            let subscription_id = data_object
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(account) = ba_by_subscription(&state, subscription_id).await? {
                ba_hint = account["id"].as_str().map(str::to_owned);
                deleted_customer = account["provider_customer_id"]
                    .as_str()
                    .map(str::to_owned);
            }
        }
        _ => {}
    }

    let stamp = now();
    let payload_text: String = String::from_utf8_lossy(&body)
        .chars()
        .take(200_000)
        .collect();
    let mut tx = state.db.pool.begin().await?;
    let inserted = insert_billing_event_tx(
        &state,
        &mut tx,
        &repo::new_id("be"),
        Some("stripe"),
        Some(&event_id),
        &event_type,
        ba_hint.as_deref(),
        &payload_text,
        &stamp,
    )
    .await?;
    if !inserted {
        let _ = tx.rollback().await;
        return Ok(Json(json!({"ok": true, "duplicate": true, "type": event_type})));
    }

    let mut ba_id: Option<String> = None;
    match event_type.as_str() {
        "checkout.session.completed" => {
            let metadata = data_object.get("metadata").cloned().unwrap_or_else(|| json!({}));
            let target = metadata
                .get("billing_account_id")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .or_else(|| {
                    data_object
                        .get("client_reference_id")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                });
            let plan = metadata
                .get("plan_code")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(target) = target.filter(|_| matches!(plan, "pro" | "team")) {
                let updated = set_billing_account_plan_tx(
                    &state,
                    &mut tx,
                    target,
                    Some(plan),
                    Some("active"),
                    None,
                )
                .await?;
                if updated {
                    let customer = data_object
                        .get("customer")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty());
                    let subscription = data_object
                        .get("subscription")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty());
                    sqlx::query(&state.db.sql(
                        "UPDATE billing_accounts SET provider='stripe',provider_customer_id=?,provider_subscription_id=? WHERE id=?",
                    ))
                    .bind(customer)
                    .bind(subscription)
                    .bind(target)
                    .execute(&mut *tx)
                    .await?;
                    ba_id = Some(target.to_owned());
                }
            }
        }
        "invoice.payment_failed" | "invoice.paid" => {
            let status = if event_type == "invoice.payment_failed" {
                "past_due"
            } else {
                "active"
            };
            let subscription_id = data_object
                .get("subscription")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(account) = ba_by_subscription(&state, subscription_id).await? {
                let target = account["id"].as_str().unwrap_or_default();
                if set_billing_account_plan_tx(
                    &state,
                    &mut tx,
                    target,
                    None,
                    Some(status),
                    None,
                )
                .await?
                {
                    ba_id = Some(target.to_owned());
                }
            }
        }
        "customer.subscription.deleted" => {
            let subscription_id = data_object
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(account) = ba_by_subscription(&state, subscription_id).await? {
                let target = account["id"].as_str().unwrap_or_default();
                let customer = account["provider_customer_id"]
                    .as_str()
                    .or(deleted_customer.as_deref());
                if set_billing_account_plan_tx(
                    &state,
                    &mut tx,
                    target,
                    Some("free"),
                    Some("active"),
                    None,
                )
                .await?
                {
                    sqlx::query(&state.db.sql(
                        "UPDATE billing_accounts SET provider='stripe',provider_customer_id=?,provider_subscription_id=NULL WHERE id=?",
                    ))
                    .bind(customer)
                    .bind(target)
                    .execute(&mut *tx)
                    .await?;
                    ba_id = Some(target.to_owned());
                }
            }
        }
        _ => {}
    }
    if let Some(ba_id) = ba_id.as_deref() {
        if ba_hint.as_deref() != Some(ba_id) {
            sqlx::query(&state.db.sql(
                "UPDATE billing_events SET billing_account_id=? WHERE provider='stripe' AND provider_event_id=?",
            ))
            .bind(ba_id)
            .bind(&event_id)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(Json(json!({
        "ok": true,
        "duplicate": false,
        "type": event_type,
        "billing_account_id": ba_id,
    })))
}

// ---------------------------------------------------------------- portal UI

fn ui_page(title: &str, actor: Option<&Actor>, body: &str) -> Html<String> {
    Html(page(title, body, actor))
}

fn ui_base(state: &AppState, headers: &HeaderMap) -> String {
    crate::ui::base_url(state, headers)
}

fn ui_render(
    state: &AppState,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    page: crate::ui::Page<'_>,
) -> Result<Response, ApiError> {
    crate::ui::render(state, headers, query, page)
}

fn t(locale: &str, key: &str) -> String {
    crate::ui::tr(locale, key, &[])
}

fn t_params(locale: &str, key: &str, params: &[(&str, &str)]) -> String {
    crate::ui::tr(locale, key, params)
}

fn actor_line(actor: &Actor, locale: &str) -> String {
    crate::ui::user_line(&actor.display_name, actor.is_admin, locale)
}

fn error_message(error: &ApiError) -> String {
    match &error.detail {
        Value::String(text) => text.clone(),
        other => other
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| other.get("error").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| other.to_string()),
    }
}

fn seat_error_message(error: &ApiError) -> String {
    let message = error_message(error);
    if message == "seat_limit_exceeded" {
        if let Value::Object(map) = &error.detail {
            let used = map.get("used").and_then(Value::as_i64).unwrap_or(0);
            let limit = map
                .get("included_seats")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            return format!("seat_limit_exceeded (used={used}, included_seats={limit})");
        }
    }
    message
}

fn org_plan_label(billing_account_id: Option<&str>, locale: &str) -> String {
    match billing_account_id.unwrap_or_default() {
        "" => "—".to_owned(),
        value if value.starts_with("plan:") => {
            let code = value.trim_start_matches("plan:");
            match code {
                "free" => {
                    if locale == "en-US" { "Free".to_owned() } else { "免费".to_owned() }
                }
                "pro" => "Pro".to_owned(),
                "team" => "Team".to_owned(),
                other => other.to_owned(),
            }
        }
        value if value.starts_with("ba_") => value.to_owned(),
        value => value.to_owned(),
    }
}

fn org_role_badge(role: &str, locale: &str) -> String {
    if role == "admin" {
        crate::ui::badge(&t(locale, "portal.orgs.role.admin"), "primary")
    } else {
        crate::ui::badge(&t(locale, "portal.orgs.role.member"), "muted")
    }
}

fn problem_summary(problem: Option<&str>, max_len: usize) -> String {
    let text = problem
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.chars().count() <= max_len {
        if text.is_empty() { "—".to_owned() } else { text }
    } else {
        let mut shortened: String = text.chars().take(max_len.saturating_sub(1)).collect();
        shortened.push('…');
        shortened
    }
}

async fn org_active_members(state: &AppState, org_id: &str) -> Result<i64, ApiError> {
    Ok(sqlx::query_scalar(&state.db.sql(
        "SELECT COUNT(*) FROM org_members WHERE org_id=? AND seat_status='active'",
    ))
    .bind(org_id)
    .fetch_one(&state.db.pool)
    .await?)
}

async fn org_active_admins(state: &AppState, org_id: &str) -> Result<i64, ApiError> {
    Ok(sqlx::query_scalar(&state.db.sql(
        "SELECT COUNT(*) FROM org_members WHERE org_id=? AND seat_status='active' AND role='admin'",
    ))
    .bind(org_id)
    .fetch_one(&state.db.pool)
    .await?)
}

async fn create_invite_payload(
    state: &AppState,
    headers: &HeaderMap,
    org_id: &str,
    body: CreateInviteBody,
) -> Result<Value, ApiError> {
    let actor = require_actor(state, headers).await?;
    assert_mutating_auth(state, headers, &actor)?;
    assert_org_admin(state, org_id, &actor.principal_id).await?;
    let org = org_row(state, org_id)
        .await?
        .ok_or_else(|| ApiError::not_found("organization not found"))?;
    if org["kind"] == "personal" {
        return Err(ApiError::bad_request(
            "cannot invite into a personal organization",
        ));
    }
    if crate::billing::org_is_past_due(state, org_id).await? {
        return Err(ApiError::forbidden(json!({"error":"billing_past_due"})));
    }
    if !matches!(body.role.as_str(), "admin" | "member") {
        return Err(ApiError::bad_request("invalid role"));
    }
    if !(1..=100).contains(&body.max_uses) {
        return Err(ApiError::bad_request("max_uses must be between 1 and 100"));
    }
    let alias = normalize_alias(body.member_alias.as_deref(), false)?;
    let usage = crate::billing::seat_usage(&state.db, org_id).await?;
    let used = usage["used"].as_i64().unwrap_or(0);
    let included = usage["included_seats"].as_i64().unwrap_or(1);
    if used >= included {
        return Err(crate::billing::seat_limit_error(&usage));
    }
    let remaining = included - used;
    let max_uses = body.max_uses.min(remaining).max(1);
    let expires_at = body.expires_in_hours.map(|hours| {
        (Utc::now() + Duration::hours(hours.clamp(1, 2160))).to_rfc3339()
    });
    let token = mint_invite_token();
    let invite_id = repo::new_id("inv");
    let stamp = now();
    sqlx::query(&state.db.sql(
        "INSERT INTO org_invites(id,org_id,token_hash,role,member_alias,max_uses,uses_count,created_by,created_at,expires_at)
         VALUES (?,?,?,?,?,?,0,?,?,?)",
    ))
    .bind(&invite_id)
    .bind(org_id)
    .bind(hash_token(&token))
    .bind(&body.role)
    .bind(&alias)
    .bind(max_uses)
    .bind(&actor.principal_id)
    .bind(&stamp)
    .bind(&expires_at)
    .execute(&state.db.pool)
    .await?;
    let row = invite_row(state, &invite_id)
        .await?
        .unwrap_or_else(|| json!({}));
    let mut payload = public_invite(&row, org["name"].as_str().map(str::to_owned));
    payload["token"] = json!(token);
    payload["invite_url"] = json!(format!(
        "{}/auth/register?invite={}",
        base_url(state, headers),
        token
    ));
    Ok(payload)
}

pub async fn ui_me(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if let Some(response) = needs_owner_response(&state).await { return Ok(response); }
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect("/auth/login?next=/ui/me/"));
    }
    let setup_complete = repo::setup_complete(&state.db, &state.config).await.unwrap_or(true);
    let me = json!({
        "principal_id": actor.principal_id,
        "display_name": actor.display_name,
        "is_admin": actor.is_admin,
        "plan_code": repo::principal_plan_code(&state.db, &actor.principal_id).await,
        "display_name_setup_required": !repo::display_name_locked(&state.db, &actor.principal_id).await.unwrap_or(false),
    });
    let banner = if setup_complete { String::new() } else {
        r#"<div class="card alert info">Setup is still in progress. <a href="/ui/setup/">Open the setup checklist</a>.</div>"#.to_owned()
    };
    Ok(ui_page("Me", Some(&actor), &format!(
        r#"{}<div class="card"><pre>{}</pre><p><a href="/ui/me/settings/">Settings</a> · <a href="/ui/me/writes/">My writes</a> · <a href="/ui/me/votes/">My votes</a></p></div>"#,
        banner,
        esc(&serde_json::to_string_pretty(&me).unwrap_or_default())
    )).into_response())
}

pub async fn ui_me_settings_get(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect("/auth/login?next=/ui/me/settings/"));
    }
    let locked = repo::display_name_locked(&state.db, &actor.principal_id).await.unwrap_or(false);
    let body = if locked {
        format!(
            r#"<div class="card"><dl class="kv"><dt>Display name</dt><dd>{}</dd><dt>Principal ID</dt><dd><code class="mono id-block">{}</code></dd></dl><p class="card-muted">显示名已设定，不可修改</p><p><a href="/ui/me/">Back</a></p></div>"#,
            esc(&actor.display_name), esc(&actor.principal_id)
        )
    } else {
        format!(
            r#"<div class="card"><form method="post" action="/ui/me/settings/">
<p><label>Display name <input name="display_name" value="{}" maxlength="32" required></label></p>
<p><button type="submit">Save</button></p></form>
<p><a href="/ui/me/">Back</a></p></div>"#,
            esc(&actor.display_name)
        )
    };
    Ok(ui_page("Settings", Some(&actor), &body).into_response())
}

#[derive(Deserialize)]
pub struct DisplayNameForm {
    display_name: String,
    #[serde(default)]
    next: Option<String>,
}

fn safe_next_path(value: Option<&str>) -> String {
    match value {
        Some(path) if path.starts_with('/') && !path.starts_with("//") => path.to_owned(),
        _ => "/ui/me/".to_owned(),
    }
}

fn encode_query(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

pub async fn ui_me_settings_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Form(form): axum::extract::Form<DisplayNameForm>,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect("/auth/login?next=/ui/me/settings/"));
    }
    assert_mutating_auth(&state, &headers, &actor)?;
    if repo::display_name_locked(&state.db, &actor.principal_id)
        .await
        .unwrap_or(false)
    {
        return Err(ApiError::bad_request("显示名已设定，不可修改"));
    }
    let name = auth::normalize_display_name(&form.display_name).map_err(|error| ApiError::bad_request(error.to_string()))?;
    let clash: Option<String> = sqlx::query_scalar(&state.db.sql(
        "SELECT id FROM principals WHERE kind='user' AND lower(display_name)=lower(?) AND id<>?",
    )).bind(&name).bind(&actor.principal_id).fetch_optional(&state.db.pool).await?;
    if clash.is_some() {
        return Ok(ui_page("Settings", Some(&actor), r#"<div class="card"><p class="error">显示名已被使用，请换一个</p></div>"#).into_response());
    }
    sqlx::query(&state.db.sql(
        "UPDATE principals SET display_name=?,display_name_locked=1 WHERE id=?",
    )).bind(&name).bind(&actor.principal_id).execute(&state.db.pool).await?;
    let personal = repo::personal_library_id(&actor.principal_id);
    sqlx::query(&state.db.sql("UPDATE libraries SET name=? WHERE id=?"))
        .bind(format!("{name} 的个人库")).bind(&personal).execute(&state.db.pool).await?;
    Ok(redirect("/ui/me/"))
}

pub async fn ui_me_setup_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect("/auth/login?next=/ui/me/setup/"));
    }
    let next = safe_next_path(params.get("next").map(String::as_str));
    if repo::display_name_locked(&state.db, &actor.principal_id)
        .await
        .unwrap_or(false)
    {
        return Ok(redirect(&next));
    }
    let locale = crate::ui::resolve_locale(&headers, &params);
    let tr = |key: &str| crate::ui::tr(&locale, key, &[]);
    let error = params.get("error").cloned().unwrap_or_default();
    let alert = if error.is_empty() { String::new() } else { format!(r#"<div class="alert error" style="margin-bottom:16px;">{}</div>"#, esc(&error)) };
    let page = crate::ui::Page::new(
        tr("portal.setup.title"),
        format!(
            r#"<div class="card"><div class="card-header"><h2>{}</h2></div><div class="card-body">
<p class="card-muted">{}</p>
<ul class="steps"><li>{}</li><li>{}</li></ul>{alert}
<form method="post" action="/ui/me/setup/">
<input type="hidden" name="next" value="{}"/>
<label>{}</label>
<input name="display_name" type="text" value="{}" maxlength="32" required autofocus style="width:100%;max-width:420px;"/>
<button type="submit" class="btn primary" style="margin-top:12px;">{}</button></form></div></div>"#,
            esc(&tr("portal.setup.card_title")),
            esc(&tr("portal.setup.welcome")),
            esc(&tr("portal.setup.unique")),
            esc(&tr("portal.setup.immutable")),
            esc(&next),
            esc(&tr("portal.setup.input_label")),
            esc(&actor.display_name),
            esc(&tr("portal.setup.submit")),
        ),
    )
    .subtitle(tr("portal.setup.subtitle"))
    .active("me")
    .user(actor.display_name.clone(), actor.is_admin)
    .status(StatusCode::OK);
    Ok(crate::ui::render(&state, &headers, &params, page)?)
}

pub async fn ui_me_setup_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Form(form): axum::extract::Form<DisplayNameForm>,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect("/auth/login?next=/ui/me/setup/"));
    }
    assert_mutating_auth(&state, &headers, &actor)?;
    if repo::display_name_locked(&state.db, &actor.principal_id)
        .await
        .unwrap_or(false)
    {
        return Err(ApiError::bad_request("显示名已设定，不可修改"));
    }
    let next = safe_next_path(form.next.as_deref());
    let name = match auth::normalize_display_name(&form.display_name) {
        Ok(name) => name,
        Err(error) => {
            let encoded = encode_query(&error.to_string());
            let next_encoded = encode_query(&next);
            return Ok(crate::server::redirect_status(
                &format!("/ui/me/setup/?next={next_encoded}&error={encoded}"),
                StatusCode::SEE_OTHER,
            ));
        }
    };
    let clash: Option<String> = sqlx::query_scalar(&state.db.sql(
        "SELECT id FROM principals WHERE kind='user' AND lower(display_name)=lower(?) AND id<>?",
    )).bind(&name).bind(&actor.principal_id).fetch_optional(&state.db.pool).await?;
    if clash.is_some() {
        let encoded = encode_query("显示名已被使用，请换一个");
        let next_encoded = encode_query(&next);
        return Ok(crate::server::redirect_status(
            &format!("/ui/me/setup/?next={next_encoded}&error={encoded}"),
            StatusCode::SEE_OTHER,
        ));
    }
    sqlx::query(&state.db.sql(
        "UPDATE principals SET display_name=?,display_name_locked=1 WHERE id=?",
    )).bind(&name).bind(&actor.principal_id).execute(&state.db.pool).await?;
    let personal = repo::personal_library_id(&actor.principal_id);
    sqlx::query(&state.db.sql("UPDATE libraries SET name=? WHERE id=?"))
        .bind(format!("{name} 的个人库")).bind(&personal).execute(&state.db.pool).await?;
    Ok(crate::server::redirect_status(&next, StatusCode::SEE_OTHER))
}

pub async fn ui_me_writes(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect("/auth/login?next=/ui/me/writes/"));
    }
    let rows = sqlx::query(&state.db.sql(
        "SELECT w.record_id,w.library_id,w.report_kind,w.confirmation,w.created_at,
                r.problem,r.status FROM write_audit_log w LEFT JOIN records r ON r.id=w.record_id
         WHERE w.principal_id=? ORDER BY w.created_at DESC LIMIT 200",
    )).bind(&actor.principal_id).fetch_all(&state.db.pool).await?;
    let mut body = String::from(r#"<div class="card"><table><thead><tr><th>Created</th><th>Record</th><th>Problem</th><th>Kind</th><th>Status</th></tr></thead><tbody>"#);
    for row in rows {
        body.push_str(&format!(
            r#"<tr><td>{}</td><td><a href="/ui/records/{}">{}</a></td><td>{}</td><td>{}</td><td>{}</td></tr>"#,
            esc(&row.try_get::<String,_>("created_at").unwrap_or_default()),
            esc(&row.try_get::<String,_>("record_id").unwrap_or_default()),
            esc(&row.try_get::<String,_>("record_id").unwrap_or_default()),
            esc(&row.try_get::<Option<String>,_>("problem").ok().flatten().unwrap_or_default()),
            esc(&row.try_get::<String,_>("report_kind").unwrap_or_default()),
            esc(&row.try_get::<Option<String>,_>("status").ok().flatten().unwrap_or_default()),
        ));
    }
    body.push_str(r#"</tbody></table><p><a href="/ui/me/">Back</a></p></div>"#);
    Ok(ui_page("My writes", Some(&actor), &body).into_response())
}

pub async fn ui_me_votes(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect("/auth/login?next=/ui/me/votes/"));
    }
    let rows = sqlx::query(&state.db.sql(
        "SELECT f.record_id,f.vote,f.updated_at,r.problem FROM record_feedback f
         LEFT JOIN records r ON r.id=f.record_id WHERE f.principal_id=? ORDER BY f.updated_at DESC LIMIT 200",
    )).bind(&actor.principal_id).fetch_all(&state.db.pool).await?;
    let mut body = String::from(r#"<div class="card"><table><thead><tr><th>Updated</th><th>Record</th><th>Problem</th><th>Vote</th></tr></thead><tbody>"#);
    for row in rows {
        let vote = row.try_get::<i64,_>("vote").unwrap_or(0);
        body.push_str(&format!(
            r#"<tr><td>{}</td><td><a href="/ui/records/{}">{}</a></td><td>{}</td><td>{}</td></tr>"#,
            esc(&row.try_get::<String,_>("updated_at").unwrap_or_default()),
            esc(&row.try_get::<String,_>("record_id").unwrap_or_default()),
            esc(&row.try_get::<String,_>("record_id").unwrap_or_default()),
            esc(&row.try_get::<Option<String>,_>("problem").ok().flatten().unwrap_or_default()),
            if vote > 0 { "up" } else { "down" },
        ));
    }
    body.push_str(r#"</tbody></table><p><a href="/ui/me/">Back</a></p></div>"#);
    Ok(ui_page("My votes", Some(&actor), &body).into_response())
}

pub async fn ui_me_writes_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect("/auth/login?next=/ui/me/writes/"));
    }
    assert_mutating_auth(&state, &headers, &actor)?;
    Ok(redirect("/ui/me/writes/"))
}

// --------------------------------------------------------------- org portal

pub async fn ui_orgs_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    if let Some(response) = needs_owner_response(&state).await {
        return Ok(response);
    }
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect("/auth/login?next=/ui/orgs/"));
    }
    let locale = crate::ui::resolve_locale(&headers, &params);
    let base = ui_base(&state, &headers);
    repo::ensure_personal_org(&state.db, &actor.principal_id, &actor.display_name).await?;
    let rows = sqlx::query(&state.db.sql(
        "SELECT o.id,o.name,o.kind,m.role FROM organizations o
         JOIN org_members m ON m.org_id=o.id
         WHERE m.principal_id=? AND m.seat_status='active'
         ORDER BY CASE WHEN o.kind='personal' THEN 0 ELSE 1 END,o.name",
    ))
    .bind(&actor.principal_id)
    .fetch_all(&state.db.pool)
    .await?;
    let mut cards = String::new();
    for row in rows {
        let org_id: String = row.try_get("id").unwrap_or_default();
        let name: String = row.try_get("name").unwrap_or_default();
        let kind: String = row.try_get("kind").unwrap_or_else(|_| "custom".to_owned());
        let role: String = row.try_get("role").unwrap_or_else(|_| "member".to_owned());
        let title = if kind == "personal" {
            if locale == "en-US" { "Personal account".to_owned() } else { "个人账户".to_owned() }
        } else {
            name
        };
        let libraries = org_libraries(&state, &org_id).await?.len();
        let members = org_active_members(&state, &org_id).await?;
        let role_badge = org_role_badge(&role, &locale);
        let subtitle = t_params(
            &locale,
            "portal.orgs.card.libraries_members",
            &[("libraries", &libraries.to_string()), ("members", &members.to_string())],
        );
        cards.push_str(&format!(
            r#"
  <div class="card" style="margin-bottom:16px;">
    <div class="card-header"><h2>{} {}</h2></div>
    <div class="card-body">
      <p class="card-muted">{}</p>
      <p><a class="btn" href="{}/ui/orgs/{}/">{}</a></p>
    </div>
  </div>"#,
            esc(&title),
            role_badge,
            esc(&subtitle),
            esc(&base),
            esc(&org_id),
            esc(&t(&locale, "portal.orgs.enter")),
        ));
    }
    if cards.is_empty() {
        cards.push_str(&format!(r#"<div class="empty"><div>{}</div></div>"#, esc(&t(&locale, "portal.orgs.empty"))));
    }
    let body = format!(
        r#"
  <div style="margin-bottom:16px;">
    <a class="btn primary" href="{}/ui/orgs/new/">{}</a>
  </div>{}"#,
        esc(&base),
        esc(&t(&locale, "portal.orgs.create_team")),
        cards
    );
    let page = crate::ui::Page::new(t(&locale, "portal.orgs.title"), body)
        .subtitle(t(&locale, "portal.orgs.subtitle"))
        .active("orgs")
        .user(actor_line(&actor, &locale), actor.is_admin);
    ui_render(&state, &headers, &params, page)
}

pub async fn ui_org_new_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect("/auth/login?next=/ui/orgs/new/"));
    }
    let locale = crate::ui::resolve_locale(&headers, &params);
    let base = ui_base(&state, &headers);
    repo::ensure_personal_org(&state.db, &actor.principal_id, &actor.display_name).await?;
    let summary = creation_quota(&state, &actor).await?;
    let error = params.get("error").cloned().unwrap_or_default();
    let alert = if error.is_empty() {
        String::new()
    } else {
        format!(r#"<div class="alert error">{}</div>"#, esc(&error))
    };
    let body = if summary["allowed"] == Value::Bool(true) {
        format!(
            r#"
  {alert}
  <div class="card">
    <div class="card-header"><h2>{}</h2></div>
    <div class="card-body">
      <p class="card-muted">{}</p>
      <form method="post" action="{}/ui/orgs/new/">
        <label>{}<br>
          <input name="name" type="text" required maxlength="80" autofocus
                 style="width:100%;max-width:420px;" placeholder="{}">
        </label>
        <p class="card-muted" style="margin-top:8px;">{}</p>
        <button type="submit" class="btn primary" style="margin-top:12px;">{}</button>
      </form>
    </div>
  </div>
  <p style="margin-top:12px;"><a class="btn" href="{}/ui/orgs/">{}</a></p>"#,
            esc(&t(&locale, "portal.orgs.create_team")),
            esc(&t(&locale, "portal.orgs.create_team_help")),
            esc(&base),
            esc(&t(&locale, "portal.orgs.create_team_name")),
            esc(&t(&locale, "portal.orgs.create_team_name_placeholder")),
            esc(&t_params(
                &locale,
                "portal.orgs.create_team_plan_note",
                &[("plan", summary["plan_code"].as_str().unwrap_or("free"))],
            )),
            esc(&t(&locale, "portal.orgs.create_team_submit")),
            esc(&base),
            esc(&t(&locale, "common.back")),
        )
    } else {
        let personal_settings = format!(
            "{}/ui/orgs/{}/settings/",
            base,
            repo::personal_org_id(&actor.principal_id)
        );
        let (headline, detail) = if summary.get("reason").and_then(Value::as_str) == Some("upgrade_required") {
            (
                t(&locale, "portal.orgs.create_team_upgrade_title"),
                t(&locale, "portal.orgs.create_team_upgrade_body"),
            )
        } else {
            (
                t(&locale, "portal.orgs.create_team_limit_title"),
                t_params(
                    &locale,
                    "portal.orgs.create_team_limit_body",
                    &[
                        ("owned", &summary["owned"].as_i64().unwrap_or(0).to_string()),
                        ("limit", &summary["limit"].as_i64().unwrap_or(0).to_string()),
                    ],
                ),
            )
        };
        format!(
            r#"
  {alert}
  <div class="card">
    <div class="card-header"><h2>{}</h2></div>
    <div class="card-body">
      <p>{}</p>
      <div class="actions" style="margin-top:16px;">
        <a class="btn primary" href="{}">{}</a>
        <a class="btn" href="{}/ui/orgs/">{}</a>
      </div>
    </div>
  </div>"#,
            esc(&headline),
            esc(&detail),
            esc(&personal_settings),
            esc(&t(&locale, "portal.orgs.create_team_upgrade_cta")),
            esc(&base),
            esc(&t(&locale, "common.back")),
        )
    };
    let breadcrumb = crate::ui::breadcrumb(&[
        (t(&locale, "portal.orgs.title"), Some(format!("{base}/ui/orgs/"))),
        (t(&locale, "portal.orgs.create_team"), None),
    ]);
    let page = crate::ui::Page::new(t(&locale, "portal.orgs.create_team"), body)
        .subtitle(t(&locale, "portal.orgs.create_team_subtitle"))
        .active("orgs")
        .user(actor_line(&actor, &locale), actor.is_admin)
        .breadcrumb(breadcrumb);
    ui_render(&state, &headers, &params, page)
}

#[derive(Deserialize)]
pub struct OrgNameForm {
    name: String,
}

pub async fn ui_org_new_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Form(form): axum::extract::Form<OrgNameForm>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    let quota = creation_quota(&state, &actor).await?;
    if quota["allowed"] != Value::Bool(true) {
        let message = if quota.get("reason").and_then(Value::as_str) == Some("upgrade_required") {
            "team_org_upgrade_required".to_owned()
        } else {
            "team organization limit reached".to_owned()
        };
        return Ok(crate::server::redirect_status(
            &format!("/ui/orgs/new/?error={}", encode_query(&message)),
            StatusCode::SEE_OTHER,
        ));
    }
    let name = match normalize_org_name(&form.name) {
        Ok(name) => name,
        Err(error) => {
            return Ok(crate::server::redirect_status(
                &format!("/ui/orgs/new/?error={}", encode_query(&error_message(&error))),
                StatusCode::SEE_OTHER,
            ));
        }
    };
    let org_id = repo::new_id("org");
    sqlx::query(&state.db.sql("INSERT INTO organizations(id,name,kind,owner_principal_id) VALUES (?,?,'team',?)"))
        .bind(&org_id)
        .bind(&name)
        .bind(&actor.principal_id)
        .execute(&state.db.pool)
        .await?;
    sqlx::query(&state.db.sql("INSERT INTO org_members(org_id,principal_id,role,seat_status,joined_at) VALUES (?,?,'admin','active',?)"))
        .bind(&org_id)
        .bind(&actor.principal_id)
        .bind(now())
        .execute(&state.db.pool)
        .await?;
    repo::ensure_org_billing_account(&state.db, &org_id, "team_stub").await?;
    Ok(crate::server::redirect_status(
        &format!("/ui/orgs/{org_id}/"),
        StatusCode::SEE_OTHER,
    ))
}

pub async fn ui_org_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect(&format!("/auth/login?next=/ui/orgs/{org_id}/")));
    }
    let member = assert_org_active(&state, &org_id, &actor.principal_id).await?;
    let is_admin = member["role"] == "admin";
    let locale = crate::ui::resolve_locale(&headers, &params);
    let base = ui_base(&state, &headers);
    let org = org_row(&state, &org_id)
        .await?
        .ok_or_else(|| ApiError::not_found("organization not found"))?;
    let libs = org_libraries(&state, &org_id).await?;
    let members_count = org_active_members(&state, &org_id).await?;
    let used_bytes = org_storage(&state, &org_id).await?;
    let mut lib_rows: Vec<Vec<String>> = Vec::new();
    for lib in &libs {
        let library_id = lib["library_id"].as_str().unwrap_or_default();
        let stats = repo::library_stats(&state.db, library_id)
            .await?
            .unwrap_or_else(|| json!({}));
        let active = stats["records"]["by_status"]["active"].as_i64().unwrap_or(0);
        lib_rows.push(vec![
            format!(
                r#"<a class="key-link" href="{}/ui/libraries/{}/">{}</a>"#,
                esc(&base),
                esc(library_id),
                esc(lib["name"].as_str().unwrap_or_default())
            ),
            crate::ui::badge(lib["visibility"].as_str().unwrap_or_default(), "muted"),
            esc(&active.to_string()),
        ]);
    }
    let admin_actions = if is_admin {
        format!(
            r#"
  <div class="actions" style="margin:16px 0;">
    <a class="btn" href="{base}/ui/orgs/{org_id}/members/">{members}</a>
    <a class="btn" href="{base}/ui/orgs/{org_id}/settings/">{settings}</a>
  </div>
  <div class="card" style="margin-bottom:16px;">
    <div class="card-header"><h2>{create_library}</h2></div>
    <div class="card-body">
      <form method="post" action="{base}/ui/orgs/{org_id}/libraries/">
        <label>{library_name}<br>
          <input name="name" type="text" required maxlength="120" style="width:100%;max-width:420px;">
        </label>
        <p style="margin-top:12px;">
          <label>{vis_label}<br>
            <select name="visibility">
              <option value="private" selected>{vis_private}</option>
              <option value="org">{vis_org}</option>
            </select>
          </label>
        </p>
        <p class="card-muted">{vis_help}</p>
        <p><label><input type="checkbox" name="confirm_org_visibility" value="1">
          {vis_confirm}</label></p>
        <button type="submit" class="btn primary">{create_library}</button>
      </form>
    </div>
  </div>"#,
            base = esc(&base),
            org_id = esc(&org_id),
            members = esc(&t(&locale, "portal.orgs.members")),
            settings = esc(&t(&locale, "portal.orgs.settings")),
            create_library = esc(&t(&locale, "portal.orgs.create_library")),
            library_name = esc(&t(&locale, "portal.orgs.library_name")),
            vis_label = esc(&t(&locale, "portal.orgs.library_visibility")),
            vis_private = esc(&t(&locale, "portal.orgs.visibility.private")),
            vis_org = esc(&t(&locale, "portal.orgs.visibility.org")),
            vis_help = esc(&t(&locale, "portal.orgs.visibility.private_help")),
            vis_confirm = esc(&t(&locale, "portal.orgs.visibility.org_confirm")),
        )
    } else {
        String::new()
    };
    let stats = crate::ui::stat_cards(&[
        (t(&locale, "portal.orgs.stats.members"), members_count.to_string(), None),
        (t(&locale, "portal.orgs.stats.libraries"), libs.len().to_string(), None),
        (
            t(&locale, "portal.orgs.stats.storage"),
            crate::ui::format_bytes(used_bytes),
            None,
        ),
    ]);
    let breadcrumb = crate::ui::breadcrumb(&[
        (t(&locale, "portal.orgs.title"), Some(format!("{base}/ui/orgs/"))),
        (org["name"].as_str().unwrap_or(&org_id).to_owned(), None),
    ]);
    let body = format!(
        r#"
  {stats}
  {admin_actions}
  <div class="card">
    <div class="card-header"><h2>{libraries}</h2></div>
    <div class="card-body" style="padding:0;">
      {table}
    </div>
  </div>
  <p class="card-muted" style="margin-top:12px;">{hint}</p>"#,
        stats = stats,
        admin_actions = admin_actions,
        libraries = esc(&t(&locale, "portal.orgs.libraries")),
        table = crate::ui::table(
            &[
                t(&locale, "portal.orgs.table.library"),
                t(&locale, "portal.orgs.table.visibility"),
                "Active".to_owned(),
            ],
            &lib_rows,
            &t(&locale, "portal.orgs.libraries_empty"),
        ),
        hint = esc(&t(&locale, "portal.orgs.storage_preview_hint")),
    );
    let title = org["name"].as_str().unwrap_or(&org_id).to_owned();
    let page = crate::ui::Page::new(title, body)
        .subtitle(t(&locale, "portal.orgs.detail_subtitle"))
        .active("orgs")
        .user(actor_line(&actor, &locale), actor.is_admin)
        .breadcrumb(breadcrumb);
    ui_render(&state, &headers, &params, page)
}

#[derive(Deserialize)]
pub struct OrgLibraryForm {
    name: String,
    #[serde(default)]
    visibility: String,
    #[serde(default)]
    confirm_org_visibility: Option<String>,
}

pub async fn ui_org_create_library(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
    axum::extract::Form(form): axum::extract::Form<OrgLibraryForm>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    if let Err(error) = assert_org_admin(&state, &org_id, &actor.principal_id).await {
        return Ok(crate::server::redirect_status(
            &format!("/ui/orgs/{org_id}/?error={}", encode_query(&error_message(&error))),
            StatusCode::SEE_OTHER,
        ));
    }
    let name = form.name.split_whitespace().collect::<Vec<_>>().join(" ");
    let visibility = if form.visibility.is_empty() {
        "private".to_owned()
    } else {
        form.visibility.clone()
    };
    let confirm = form
        .confirm_org_visibility
        .as_deref()
        .map(|value| matches!(value, "1" | "on" | "true" | "yes"))
        .unwrap_or(false);
    let failure = if name.chars().count() < 2 || name.chars().count() > 120 {
        Some("library name must be 2–120 characters".to_owned())
    } else if !matches!(visibility.as_str(), "private" | "org") {
        Some("invalid visibility".to_owned())
    } else if visibility == "org" && !confirm {
        Some("confirm_org_visibility is required for org-visible libraries".to_owned())
    } else {
        None
    };
    if let Some(message) = failure {
        return Ok(crate::server::redirect_status(
            &format!("/ui/orgs/{org_id}/?error={}", encode_query(&message)),
            StatusCode::SEE_OTHER,
        ));
    }
    let library_id = repo::new_id("lib");
    sqlx::query(&state.db.sql(
        "INSERT INTO libraries(id,org_id,name,visibility,kind,owner_principal_id,write_buffer_hours)
         VALUES (?,?,?,?,'custom',NULL,24)",
    ))
    .bind(&library_id)
    .bind(&org_id)
    .bind(&name)
    .bind(&visibility)
    .execute(&state.db.pool)
    .await?;
    Ok(crate::server::redirect_status(
        &format!("/ui/libraries/{library_id}/"),
        StatusCode::SEE_OTHER,
    ))
}

pub async fn ui_org_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect(&format!("/auth/login?next=/ui/orgs/{org_id}/members/")));
    }
    if assert_org_admin(&state, &org_id, &actor.principal_id).await.is_err() {
        return Err(ApiError::not_found("organization not found"));
    }
    let locale = crate::ui::resolve_locale(&headers, &params);
    let base = ui_base(&state, &headers);
    let org = org_row(&state, &org_id)
        .await?
        .ok_or_else(|| ApiError::not_found("organization not found"))?;
    let q = params.get("q").cloned().unwrap_or_default();
    let error = params.get("error").cloned().unwrap_or_default();
    let invite_url = params.get("invite_url").cloned().unwrap_or_default();

    let rows = sqlx::query(&state.db.sql(
        "SELECT m.org_id,m.principal_id,m.role,m.seat_status,m.joined_at,m.alias,p.display_name
         FROM org_members m LEFT JOIN principals p ON p.id=m.principal_id
         WHERE m.org_id=? AND m.seat_status='active'
         ORDER BY m.role DESC, COALESCE(m.alias,p.display_name), m.principal_id",
    ))
    .bind(&org_id)
    .fetch_all(&state.db.pool)
    .await?;

    let mut search_hits: Vec<Value> = Vec::new();
    let trimmed = q.trim();
    if trimmed.chars().count() >= 2 {
        let pattern = format!("%{}%", trimmed.to_lowercase());
        let hits = sqlx::query(&state.db.sql(
            "SELECT id,kind,display_name,created_at FROM principals
             WHERE kind='user' AND (lower(display_name) LIKE ? OR id LIKE ?)
             ORDER BY display_name LIMIT 10",
        ))
        .bind(&pattern)
        .bind(format!("%{trimmed}%"))
        .fetch_all(&state.db.pool)
        .await?;
        for hit in hits {
            search_hits.push(json!({
                "principal_id": hit.try_get::<String,_>("id").unwrap_or_default(),
                "display_name": hit.try_get::<String,_>("display_name").unwrap_or_default(),
            }));
        }
    }

    let sole_admin = org_active_admins(&state, &org_id).await? <= 1;
    let mut member_rows: Vec<Vec<String>> = Vec::new();
    for row in rows {
        let pid: String = row.try_get("principal_id").unwrap_or_default();
        let role: String = row.try_get("role").unwrap_or_else(|_| "member".to_owned());
        let seat: String = row.try_get("seat_status").unwrap_or_default();
        let alias: Option<String> = row.try_get("alias").ok().flatten();
        let display: Option<String> = row.try_get("display_name").ok().flatten();
        let joined: String = row.try_get("joined_at").unwrap_or_default();
        let is_last_admin = sole_admin && role == "admin" && seat == "active";
        let remove = if seat == "active" && !is_last_admin {
            format!(
                r#"<form method="post" action="{base}/ui/orgs/{org_id}/members/remove/" onsubmit="return confirm('{}');" style="display:inline;"><input type="hidden" name="principal_id" value="{pid}"><button type="submit" class="btn">{label}</button></form>"#,
                crate::ui::escape(&t(&locale, "portal.orgs.members.remove_confirm")).replace('\'', "\\'"),
                base = esc(&base),
                org_id = esc(&org_id),
                pid = esc(&pid),
                label = esc(&t(&locale, "portal.orgs.members.remove")),
            )
        } else if is_last_admin {
            format!(r#"<span class="card-muted">{}</span>"#, esc(&t(&locale, "portal.orgs.members.last_admin")))
        } else {
            String::new()
        };
        member_rows.push(vec![
            esc(alias.as_deref().unwrap_or("—")),
            esc(display.as_deref().unwrap_or(&pid)),
            format!("<code>{}</code>", esc(&pid)),
            org_role_badge(&role, &locale),
            esc(&joined),
            remove,
        ]);
    }

    let mut search_options = String::new();
    for hit in &search_hits {
        let pid = hit["principal_id"].as_str().unwrap_or_default();
        let name = hit["display_name"].as_str().unwrap_or(pid);
        search_options.push_str(&format!(
            r#"<option value="{}">{} ({})</option>"#,
            esc(pid),
            esc(name),
            esc(pid)
        ));
    }
    let alert = if error.is_empty() {
        String::new()
    } else {
        format!(r#"<div class="alert error">{}</div>"#, esc(&error))
    };
    let invite_flash = if invite_url.is_empty() {
        String::new()
    } else {
        format!(
            r#"
  <div class="alert success" style="margin-bottom:16px;">
    <p style="margin:0 0 8px;">{}</p>
    <div class="copy-row">
      <input class="copy-input" type="text" readonly value="{}" onclick="this.select();" style="width:100%;max-width:640px;" />
      <button type="button" class="btn primary" onclick="ma3CopyFrom(this)">{}</button>
    </div>
  </div>"#,
            esc(&t(&locale, "portal.orgs.invites.created")),
            esc(&invite_url),
            esc(&t(&locale, "common.copy")),
        )
    };

    let usage = match crate::billing::seat_usage(&state.db, &org_id).await {
        Ok(usage) => usage,
        Err(_) => {
            let active = org_active_members(&state, &org_id).await.unwrap_or(0);
            json!({
                "used": active,
                "active_members": active,
                "pending_invite_uses": 0,
                "included_seats": if org["kind"] == "personal" { 1 } else { 3 },
            })
        }
    };
    let seats_used = usage["used"].as_i64().unwrap_or(0);
    let seats_limit = usage["included_seats"].as_i64().unwrap_or(1);
    let seats_pending = usage["pending_invite_uses"].as_i64().unwrap_or(0);
    let mut seats_label = t_params(
        &locale,
        "portal.orgs.members.seats",
        &[("used", &seats_used.to_string()), ("limit", &seats_limit.to_string())],
    );
    if seats_pending > 0 {
        seats_label = format!(
            "{} {}",
            seats_label,
            t_params(
                &locale,
                "portal.orgs.members.seats_pending",
                &[("pending", &seats_pending.to_string())],
            )
        );
    }
    let seats_banner = format!(
        r#"
  <div class="card" style="margin-bottom:16px;" data-testid="org-seats-banner">
    <div class="card-body" style="display:flex;align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap;">
      <div><strong data-testid="org-seats-used-limit">{}</strong></div>
    </div>
  </div>"#,
        esc(&seats_label)
    );

    let org_kind = org["kind"].as_str().unwrap_or("");
    let is_personal = org_kind == "personal";
    let at_or_over_cap = seats_used >= seats_limit;
    let over_cap = seats_used > seats_limit;

    let manage_section = if is_personal {
        format!(
            r#"<div class="alert info" style="margin-bottom:16px;" data-testid="org-personal-only">{}</div>"#,
            esc(&t(&locale, "portal.orgs.members.personal_only"))
        )
    } else {
        let mut cap_note = String::new();
        if over_cap {
            cap_note = format!(
                r#"<div class="alert warning" style="margin-bottom:12px;" data-testid="org-seats-over">{}</div>"#,
                esc(&t_params(
                    &locale,
                    "portal.orgs.members.seats_over",
                    &[("used", &seats_used.to_string()), ("limit", &seats_limit.to_string())],
                ))
            );
        } else if at_or_over_cap {
            cap_note = format!(
                r#"<div class="alert warning" style="margin-bottom:12px;" data-testid="org-seats-at-cap">{}</div>"#,
                esc(&t(&locale, "portal.orgs.members.seats_at_cap"))
            );
        }
        let remaining = (seats_limit - seats_used).max(0);
        let max_uses_default = if remaining <= 0 { 0 } else { 1 };
        let max_uses_attr = if remaining > 0 {
            format!(r#"min="1" max="{remaining}""#)
        } else {
            r#"min="0" max="0""#.to_owned()
        };
        let disabled = if remaining <= 0 { " disabled" } else { "" };
        let invite_btn_class = if remaining <= 0 { "btn" } else { "btn primary" };
        let add_btn_class = if remaining <= 0 { "btn" } else { "btn primary" };
        format!(
            r#"
  {cap_note}
  <div class="card" style="margin-bottom:16px;">
    <div class="card-header"><h2>{invites_title}</h2></div>
    <div class="card-body">
      <p class="card-muted">{invites_help}</p>
      <form method="post" action="{base}/ui/orgs/{org_id}/invites/">
        <p><label>{alias_label}<br>
          <input name="member_alias" type="text" maxlength="32" placeholder="{alias_hint}" style="width:100%;max-width:320px;"{disabled}>
        </label></p>
        <p style="margin-top:8px;">
          <label>{role_label}
            <select name="role"{disabled}><option value="member" selected>member</option><option value="admin">admin</option></select>
          </label>
        </p>
        <p style="margin-top:8px;">
          <label>{max_uses_label}
            <input name="max_uses" type="number" {max_uses_attr} value="{max_uses_default}" style="width:80px;"{disabled}>
          </label>
          <label style="margin-left:12px;">{expires_label}
            <input name="expires_in_hours" type="number" min="1" max="2160" value="168" style="width:100px;"{disabled}>
          </label>
        </p>
        <button type="submit" class="{invite_btn_class}"{disabled}>{invite_create}</button>
      </form>
    </div>
  </div>
  <div class="card" style="margin-bottom:16px;">
    <div class="card-header"><h2>{add_title}</h2></div>
    <div class="card-body">
      <p class="card-muted">{add_help}</p>
      <form method="get" action="{base}/ui/orgs/{org_id}/members/" style="margin-bottom:12px;">
        <input name="q" type="search" value="{q}" placeholder="{search_placeholder}" style="width:100%;max-width:420px;">
        <button type="submit" class="btn">{search_label}</button>
      </form>
      <form method="post" action="{base}/ui/orgs/{org_id}/members/">
        <label>{pick_user}<br>
          <select name="principal_id" required style="min-width:320px;"{disabled}>
            <option value="">{pick_placeholder}</option>
            {search_options}
          </select>
        </label>
        <p style="margin-top:8px;"><label>{or_principal}<br>
          <input name="principal_id_manual" type="text" placeholder="user:…" style="width:100%;max-width:420px;"{disabled}>
        </label></p>
        <p style="margin-top:8px;"><label>{or_display_name}<br>
          <input name="display_name" type="text" style="width:100%;max-width:420px;"{disabled}>
        </label></p>
        <p style="margin-top:8px;"><label>{alias_label}<br>
          <input name="alias" type="text" maxlength="32" placeholder="{alias_hint}" style="width:100%;max-width:420px;"{disabled}>
        </label></p>
        <p style="margin-top:8px;"><label>{role_label}
          <select name="role"{disabled}><option value="member">member</option><option value="admin">admin</option></select>
        </label></p>
        <button type="submit" class="{add_btn_class}"{disabled}>{add_title}</button>
      </form>
    </div>
  </div>"#,
            cap_note = cap_note,
            invites_title = esc(&t(&locale, "portal.orgs.invites.title")),
            invites_help = esc(&t(&locale, "portal.orgs.invites.help")),
            base = esc(&base),
            org_id = esc(&org_id),
            alias_label = esc(&t(&locale, "portal.orgs.invites.alias")),
            alias_hint = esc(&t(&locale, "portal.orgs.invites.alias_hint")),
            disabled = disabled,
            role_label = esc(&t(&locale, "portal.orgs.members.role")),
            max_uses_label = esc(&t(&locale, "portal.orgs.invites.max_uses")),
            max_uses_attr = max_uses_attr,
            max_uses_default = max_uses_default,
            expires_label = esc(&t(&locale, "portal.orgs.invites.expires_hours")),
            invite_btn_class = invite_btn_class,
            invite_create = esc(&t(&locale, "portal.orgs.invites.create")),
            add_title = esc(&t(&locale, "portal.orgs.members.add")),
            add_help = esc(&t(&locale, "portal.orgs.members.add_help")),
            q = esc(&q),
            search_placeholder = esc(&t(&locale, "portal.orgs.members.search_placeholder")),
            search_label = esc(&t(&locale, "portal.orgs.members.search")),
            pick_user = esc(&t(&locale, "portal.orgs.members.pick_user")),
            pick_placeholder = esc(&t(&locale, "portal.orgs.members.pick_placeholder")),
            search_options = search_options,
            or_principal = esc(&t(&locale, "portal.orgs.members.or_principal")),
            or_display_name = esc(&t(&locale, "portal.orgs.members.or_display_name")),
            add_btn_class = add_btn_class,
        )
    };
    let org_name = org["name"].as_str().unwrap_or(&org_id).to_owned();
    let breadcrumb = crate::ui::breadcrumb(&[
        (t(&locale, "portal.orgs.title"), Some(format!("{base}/ui/orgs/"))),
        (org_name.clone(), Some(format!("{base}/ui/orgs/{org_id}/"))),
        (t(&locale, "portal.orgs.members"), None),
    ]);
    let body = format!(
        r#"
  {alert}
  {invite_flash}
  {seats_banner}
  {manage_section}
  <div class="card">
    <div class="card-body" style="padding:0;">
      {table}
    </div>
  </div>"#,
        alert = alert,
        invite_flash = invite_flash,
        seats_banner = seats_banner,
        manage_section = manage_section,
        table = crate::ui::table(
            &[
                t(&locale, "portal.orgs.members.alias"),
                t(&locale, "portal.orgs.members.display_name"),
                "Principal ID".to_owned(),
                t(&locale, "portal.orgs.members.role"),
                t(&locale, "common.created_at"),
                String::new(),
            ],
            &member_rows,
            &t(&locale, "portal.orgs.members.empty"),
        ),
    );
    let page = crate::ui::Page::new(t(&locale, "portal.orgs.members"), body)
        .subtitle(org_name)
        .active("orgs")
        .user(actor_line(&actor, &locale), actor.is_admin)
        .breadcrumb(breadcrumb);
    ui_render(&state, &headers, &params, page)
}

#[derive(Deserialize)]
pub struct InviteForm {
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    max_uses: Option<String>,
    #[serde(default)]
    expires_in_hours: Option<String>,
    #[serde(default)]
    member_alias: Option<String>,
}

pub async fn ui_org_invite_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
    axum::extract::Form(form): axum::extract::Form<InviteForm>,
) -> Result<Response, ApiError> {
    let max_uses = match form
        .max_uses
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::parse::<i64>)
        .transpose()
    {
        Ok(value) => value.unwrap_or(1),
        Err(_) => {
            return Ok(crate::server::redirect_status(
                &format!(
                    "/ui/orgs/{org_id}/members/?error={}",
                    encode_query("max_uses must be a number")
                ),
                StatusCode::SEE_OTHER,
            ));
        }
    };
    let expires_in_hours = match form
        .expires_in_hours
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::parse::<i64>)
        .transpose()
    {
        Ok(value) => value.unwrap_or(168),
        Err(_) => {
            return Ok(crate::server::redirect_status(
                &format!(
                    "/ui/orgs/{org_id}/members/?error={}",
                    encode_query("expires_in_hours must be a number")
                ),
                StatusCode::SEE_OTHER,
            ));
        }
    };
    let body = CreateInviteBody {
        role: form.role.unwrap_or_else(|| "member".to_owned()),
        max_uses,
        expires_in_hours: Some(expires_in_hours),
        member_alias: form.member_alias,
    };
    match create_invite_payload(&state, &headers, &org_id, body).await {
        Ok(created) => {
            let invite_url = created["invite_url"].as_str().unwrap_or_default();
            Ok(crate::server::redirect_status(
                &format!(
                    "/ui/orgs/{org_id}/members/?invite_url={}",
                    url::form_urlencoded::byte_serialize(invite_url.as_bytes()).collect::<String>()
                ),
                StatusCode::SEE_OTHER,
            ))
        }
        Err(error) => Ok(crate::server::redirect_status(
            &format!(
                "/ui/orgs/{org_id}/members/?error={}",
                encode_query(&seat_error_message(&error))
            ),
            StatusCode::SEE_OTHER,
        )),
    }
}

#[derive(Deserialize)]
pub struct AddMemberForm {
    #[serde(default)]
    principal_id: Option<String>,
    #[serde(default)]
    principal_id_manual: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    alias: Option<String>,
}

pub async fn ui_org_members_add(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
    axum::extract::Form(form): axum::extract::Form<AddMemberForm>,
) -> Result<Response, ApiError> {
    let principal = form
        .principal_id
        .filter(|value| !value.trim().is_empty())
        .or(form.principal_id_manual.filter(|value| !value.trim().is_empty()));
    let body = AddMemberBody {
        principal_id: principal,
        username: None,
        display_name: form.display_name.filter(|value| !value.trim().is_empty()),
        role: form.role.unwrap_or_else(|| "member".to_owned()),
        alias: form.alias.filter(|value| !value.trim().is_empty()),
    };
    match api_add_member(State(state), headers, Path(org_id.clone()), Json(body)).await {
        Ok(_) => Ok(crate::server::redirect_status(
            &format!("/ui/orgs/{org_id}/members/"),
            StatusCode::SEE_OTHER,
        )),
        Err(error) => Ok(crate::server::redirect_status(
            &format!(
                "/ui/orgs/{org_id}/members/?error={}",
                encode_query(&seat_error_message(&error))
            ),
            StatusCode::SEE_OTHER,
        )),
    }
}

#[derive(Deserialize)]
pub struct RemoveMemberForm {
    principal_id: String,
}

pub async fn ui_org_members_remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
    axum::extract::Form(form): axum::extract::Form<RemoveMemberForm>,
) -> Result<Response, ApiError> {
    match api_remove_member(State(state), headers, Path((org_id.clone(), form.principal_id))).await {
        Ok(_) => Ok(crate::server::redirect_status(
            &format!("/ui/orgs/{org_id}/members/"),
            StatusCode::SEE_OTHER,
        )),
        Err(error) => Ok(crate::server::redirect_status(
            &format!(
                "/ui/orgs/{org_id}/members/?error={}",
                encode_query(&error_message(&error))
            ),
            StatusCode::SEE_OTHER,
        )),
    }
}

pub async fn ui_org_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect(&format!("/auth/login?next=/ui/orgs/{org_id}/settings/")));
    }
    if assert_org_admin(&state, &org_id, &actor.principal_id).await.is_err() {
        return Err(ApiError::not_found("organization not found"));
    }
    let locale = crate::ui::resolve_locale(&headers, &params);
    let base = ui_base(&state, &headers);
    let org = org_row(&state, &org_id)
        .await?
        .ok_or_else(|| ApiError::not_found("organization not found"))?;
    let billing_id = org["billing_account_id"].as_str().unwrap_or_default();
    let plan_source = if billing_id.starts_with("ba_") {
        let plan: Option<String> = sqlx::query_scalar(&state.db.sql(
            "SELECT plan_code FROM billing_accounts WHERE id=?",
        ))
        .bind(billing_id)
        .fetch_optional(&state.db.pool)
        .await?;
        plan.map(|plan| format!("plan:{plan}"))
    } else if billing_id.is_empty() {
        None
    } else {
        Some(billing_id.to_owned())
    };
    let plan_label = org_plan_label(plan_source.as_deref(), &locale);
    let upgrade_block = if org["kind"] == "personal" {
        let creation = creation_quota(&state, &actor).await?;
        if creation["allowed"] != Value::Bool(true)
            && creation.get("reason").and_then(Value::as_str) == Some("upgrade_required")
        {
            format!(
                r#"<div class="alert info" style="margin-top:16px;">{}</div>"#,
                esc(&t(&locale, "portal.orgs.settings.upgrade_for_team"))
            )
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    let body = format!(
        r#"
  <div class="card">
    <div class="card-body">
      <dl class="kv">
        <dt>{name}</dt><dd>{org_name}</dd>
        <dt>{kind}</dt><dd>{org_kind}</dd>
        <dt>{plan}</dt><dd>{plan_label}</dd>
      </dl>
      {upgrade_block}
      <p class="card-muted">{hint}</p>
    </div>
  </div>"#,
        name = esc(&t(&locale, "portal.orgs.settings.name")),
        org_name = esc(org["name"].as_str().unwrap_or_default()),
        kind = esc(&t(&locale, "portal.orgs.settings.kind")),
        org_kind = esc(org["kind"].as_str().unwrap_or_default()),
        plan = esc(&t(&locale, "portal.orgs.settings.plan")),
        plan_label = esc(&plan_label),
        upgrade_block = upgrade_block,
        hint = esc(&t(&locale, "portal.orgs.settings.billing_hint")),
    );
    let org_name = org["name"].as_str().unwrap_or(&org_id).to_owned();
    let breadcrumb = crate::ui::breadcrumb(&[
        (t(&locale, "portal.orgs.title"), Some(format!("{base}/ui/orgs/"))),
        (org_name.clone(), Some(format!("{base}/ui/orgs/{org_id}/"))),
        (t(&locale, "portal.orgs.settings"), None),
    ]);
    let page = crate::ui::Page::new(t(&locale, "portal.orgs.settings"), body)
        .subtitle(org_name)
        .active("orgs")
        .user(actor_line(&actor, &locale), actor.is_admin)
        .breadcrumb(breadcrumb);
    ui_render(&state, &headers, &params, page)
}

// ---------------------------------------------------------- library UI extras

pub async fn ui_library_grants(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect(&format!("/auth/login?next=/ui/libraries/{library_id}/grants/")));
    }
    if !crate::server::can_maintain(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    let locale = crate::ui::resolve_locale(&headers, &params);
    let base = ui_base(&state, &headers);
    let lib = repo::library(&state.db, &library_id)
        .await?
        .ok_or_else(|| ApiError::not_found("library not found"))?;
    let grants = repo::list_library_grants(&state.db, &library_id).await?;
    let mut rows: Vec<Vec<String>> = Vec::new();
    for grant in grants {
        let pid = grant["principal_id"].as_str().unwrap_or_default();
        rows.push(vec![
            esc(grant["display_name"].as_str().unwrap_or(pid)),
            format!("<code>{}</code>", esc(pid)),
            crate::ui::badge(grant["role"].as_str().unwrap_or_default(), "muted"),
            esc(grant["created_at"].as_str().unwrap_or_default()),
            format!(
                r#"<form method="post" action="{base}/ui/libraries/{library_id}/grants/remove/" style="display:inline;"><input type="hidden" name="principal_id" value="{pid}"><button type="submit" class="btn">{label}</button></form>"#,
                base = esc(&base),
                library_id = esc(&library_id),
                pid = esc(pid),
                label = esc(&t(&locale, "portal.library.grants.remove")),
            ),
        ]);
    }
    let error = params.get("error").cloned().unwrap_or_default();
    let alert = if error.is_empty() {
        String::new()
    } else {
        format!(r#"<div class="alert error">{}</div>"#, esc(&error))
    };
    let body = format!(
        r#"
  {alert}
  <div class="alert info">{layer_hint}</div>
  <div class="card" style="margin-top:16px;">
    <div class="card-header"><h2>{add_title}</h2></div>
    <div class="card-body">
      <form method="post" action="{base}/ui/libraries/{library_id}/grants/">
        <p><label>Principal ID<br><input name="principal_id" type="text" placeholder="user:…" style="width:100%;max-width:420px;"></label></p>
        <p><label>{or_display_name}<br><input name="display_name" type="text" style="width:100%;max-width:420px;"></label></p>
        <p><label>{role_label}
          <select name="role"><option value="reader">reader</option><option value="writer">writer</option><option value="maintainer">maintainer</option></select>
        </label></p>
        <button type="submit" class="btn primary">{add_title}</button>
      </form>
    </div>
  </div>
  <div class="card" style="margin-top:16px;">
    <div class="card-body" style="padding:0;">
      {table}
    </div>
  </div>
  <p style="margin-top:12px;"><a class="btn" href="{base}/ui/libraries/{library_id}/">{back}</a></p>"#,
        alert = alert,
        layer_hint = esc(&t(&locale, "portal.library.grants.layer_hint")),
        add_title = esc(&t(&locale, "portal.library.grants.add")),
        base = esc(&base),
        library_id = esc(&library_id),
        or_display_name = esc(&t(&locale, "portal.orgs.members.or_display_name")),
        role_label = esc(&t(&locale, "portal.library.grants.role")),
        table = crate::ui::table(
            &[
                "Display name".to_owned(),
                "Principal ID".to_owned(),
                t(&locale, "portal.library.grants.role"),
                t(&locale, "common.created_at"),
                String::new(),
            ],
            &rows,
            &t(&locale, "portal.library.grants.empty"),
        ),
        back = esc(&t(&locale, "common.back")),
    );
    let lib_name = lib["name"].as_str().unwrap_or(&library_id).to_owned();
    let breadcrumb = crate::ui::breadcrumb(&[
        (t(&locale, "nav.libraries"), Some(format!("{base}/ui/libraries/"))),
        (lib_name.clone(), Some(format!("{base}/ui/libraries/{library_id}/"))),
        (t(&locale, "portal.library.grants.title"), None),
    ]);
    let page = crate::ui::Page::new(t(&locale, "portal.library.grants.title"), body)
        .subtitle(lib_name)
        .active("libraries")
        .user(actor_line(&actor, &locale), actor.is_admin)
        .breadcrumb(breadcrumb);
    ui_render(&state, &headers, &params, page)
}

#[derive(Deserialize)]
pub struct AddGrantForm {
    #[serde(default)]
    principal_id: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    role: Option<String>,
}

pub async fn ui_library_grants_add(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
    axum::extract::Form(form): axum::extract::Form<AddGrantForm>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    if !crate::server::can_maintain(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    let mut principal = form.principal_id.filter(|value| !value.trim().is_empty());
    if principal.is_none() {
        if let Some(name) = form.display_name.filter(|value| !value.trim().is_empty()) {
            let normalized = name.split_whitespace().collect::<Vec<_>>().join(" ");
            principal = sqlx::query_scalar(&state.db.sql(
                "SELECT id FROM principals WHERE kind='user' AND lower(display_name)=lower(?)",
            ))
            .bind(&normalized)
            .fetch_optional(&state.db.pool)
            .await?;
            if principal.is_none() {
                return Ok(crate::server::redirect_status(
                    &format!(
                        "/ui/libraries/{library_id}/grants/?error={}",
                        encode_query("principal not found")
                    ),
                    StatusCode::SEE_OTHER,
                ));
            }
        }
    }
    let Some(principal) = principal else {
        return Ok(crate::server::redirect_status(
            &format!(
                "/ui/libraries/{library_id}/grants/?error={}",
                encode_query("principal_id or display_name is required")
            ),
            StatusCode::SEE_OTHER,
        ));
    };
    let role = form.role.unwrap_or_else(|| "reader".to_owned());
    match repo::add_library_grant(&state.db, &library_id, &principal, &role, &actor.principal_id).await {
        Ok(()) => Ok(crate::server::redirect_status(
            &format!("/ui/libraries/{library_id}/grants/"),
            StatusCode::SEE_OTHER,
        )),
        Err(error) => Ok(crate::server::redirect_status(
            &format!(
                "/ui/libraries/{library_id}/grants/?error={}",
                encode_query(&error.to_string())
            ),
            StatusCode::SEE_OTHER,
        )),
    }
}

pub async fn ui_library_grants_remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
    axum::extract::Form(form): axum::extract::Form<RemoveMemberForm>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    if !crate::server::can_maintain(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    repo::remove_library_grant(&state.db, &library_id, &form.principal_id).await?;
    Ok(crate::server::redirect_status(
        &format!("/ui/libraries/{library_id}/grants/"),
        StatusCode::SEE_OTHER,
    ))
}

const RECORD_STATUS_FILTERS: &[&str] = &["all", "active", "buffered", "draft", "invalid", "trashed"];
const RECORDS_PER_PAGE: i64 = 50;

pub async fn ui_library_records(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect(&format!("/auth/login?next=/ui/libraries/{library_id}/records/")));
    }
    if !crate::server::can_maintain(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    let locale = crate::ui::resolve_locale(&headers, &params);
    let base = ui_base(&state, &headers);
    let lib = repo::library(&state.db, &library_id)
        .await?
        .ok_or_else(|| ApiError::not_found("library not found"))?;
    let status = params
        .get("status")
        .map(String::as_str)
        .filter(|value| RECORD_STATUS_FILTERS.contains(value))
        .unwrap_or("all")
        .to_owned();
    let page_num = params
        .get("page")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let offset = (page_num - 1) * RECORDS_PER_PAGE;
    let (records, total) = repo::list_library_records(
        &state.db,
        &library_id,
        if status == "all" { None } else { Some(status.as_str()) },
        RECORDS_PER_PAGE,
        offset,
    )
    .await?;
    let mut rows: Vec<Vec<String>> = Vec::new();
    for record in records {
        let rid = record["id"].as_str().unwrap_or_default();
        let st = record["status"].as_str().unwrap_or_default();
        let owned = record["created_by"].as_str() == Some(actor.principal_id.as_str());
        let (problem_cell, outcome_cell, detail) = if st == "buffered" && !owned {
            (
                esc(&t(&locale, "portal.library.records.buffered_hidden")),
                "—".to_owned(),
                String::new(),
            )
        } else {
            (
                esc(&problem_summary(record["problem"].as_str(), 80)),
                esc(record["outcome"].as_str().unwrap_or_default()),
                format!(
                    r#"<a class="key-link" href="{}/ui/records/{}/">{}</a>"#,
                    esc(&base),
                    esc(rid),
                    esc(&t(&locale, "portal.library.records.detail"))
                ),
            )
        };
        rows.push(vec![
            esc(record["created_at"].as_str().unwrap_or_default()),
            problem_cell,
            crate::ui::badge(st, "muted"),
            outcome_cell,
            detail,
        ]);
    }
    let total_pages = ((total + RECORDS_PER_PAGE - 1) / RECORDS_PER_PAGE).max(1);
    let mut footer = format!(
        r#"<div class="list-footer"><span class="list-total">{}</span>"#,
        esc(&crate::ui::tr(&locale, "shell.list.total", &[("count", &total.to_string())]))
    );
    let mut prev_query = HashMap::new();
    if status != "all" {
        prev_query.insert("status".to_owned(), status.clone());
    }
    let mut next_query = prev_query.clone();
    let with_page = |query: &HashMap<String, String>, page: i64| -> String {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in query {
            serializer.append_pair(key, value);
        }
        serializer.append_pair("page", &page.to_string());
        serializer.finish()
    };
    if page_num > 1 {
        let qs = with_page(&prev_query, page_num - 1);
        footer.push_str(&format!(
            r#"<a class="btn" href="{}/ui/libraries/{}/records/?{}">{}</a>"#,
            esc(&base),
            esc(&library_id),
            esc(&qs),
            esc(&crate::ui::tr(&locale, "shell.pagination.prev", &[]))
        ));
    }
    footer.push_str(&format!(
        r#"<span class="list-total">{}</span>"#,
        esc(&crate::ui::tr(
            &locale,
            "shell.pagination.current",
            &[
                ("page", &page_num.to_string()),
                ("total_pages", &total_pages.to_string()),
            ],
        ))
    ));
    if page_num < total_pages {
        let qs = with_page(&next_query, page_num + 1);
        footer.push_str(&format!(
            r#"<a class="btn" href="{}/ui/libraries/{}/records/?{}">{}</a>"#,
            esc(&base),
            esc(&library_id),
            esc(&qs),
            esc(&crate::ui::tr(&locale, "shell.pagination.next", &[]))
        ));
    }
    next_query.clear();
    footer.push_str("</div>");
    let body = format!(
        r#"
  <div class="card">
    <div class="card-body" style="padding:0;">
      {table}
    </div>
  </div>
  {footer}
  <p style="margin-top:12px;"><a class="btn" href="{base}/ui/libraries/{library_id}/">{back}</a></p>"#,
        table = crate::ui::table(
            &[
                t(&locale, "portal.writes.table.time"),
                t(&locale, "portal.writes.table.problem"),
                "Status".to_owned(),
                "Outcome".to_owned(),
                String::new(),
            ],
            &rows,
            &t(&locale, "portal.library.records.empty"),
        ),
        footer = footer,
        base = esc(&base),
        library_id = esc(&library_id),
        back = esc(&t(&locale, "common.back")),
    );
    let lib_name = lib["name"].as_str().unwrap_or(&library_id).to_owned();
    let breadcrumb = crate::ui::breadcrumb(&[
        (t(&locale, "nav.libraries"), Some(format!("{base}/ui/libraries/"))),
        (lib_name.clone(), Some(format!("{base}/ui/libraries/{library_id}/"))),
        (t(&locale, "portal.library.records.title"), None),
    ]);
    let page = crate::ui::Page::new(t(&locale, "portal.library.records.title"), body)
        .subtitle(lib_name)
        .active("libraries")
        .user(actor_line(&actor, &locale), actor.is_admin)
        .breadcrumb(breadcrumb);
    ui_render(&state, &headers, &params, page)
}

pub async fn ui_library_storage(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect(&format!("/auth/login?next=/ui/libraries/{library_id}/storage/")));
    }
    if !crate::server::can_read(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    let locale = crate::ui::resolve_locale(&headers, &params);
    let base = ui_base(&state, &headers);
    let lib = repo::library(&state.db, &library_id)
        .await?
        .ok_or_else(|| ApiError::not_found("library not found"))?;
    let storage = repo::library_storage(&state.db, &library_id).await?;
    let used = storage["used_bytes"].as_i64().unwrap_or(0);
    let record_count = storage["record_count"].as_i64().unwrap_or(0);
    let is_personal_owner = lib["kind"].as_str() == Some("personal")
        && lib["owner_principal_id"].as_str() == Some(actor.principal_id.as_str());
    let (meter, tier_block) = if is_personal_owner {
        let paid = state
            .config
            .paid_principal_ids
            .iter()
            .any(|id| id == &actor.principal_id)
            || repo::principal_plan_code(&state.db, &actor.principal_id).await == "pro";
        let tier = state
            .config
            .principal_storage_tiers
            .get(&actor.principal_id)
            .cloned()
            .unwrap_or_else(|| if paid { "paid".to_owned() } else { "free".to_owned() });
        let limit = match tier.as_str() {
            "paid" => state.config.personal_library_quota_bytes_paid,
            "unlimited" => i64::MAX,
            _ => state.config.personal_library_quota_bytes_free,
        };
        let label = t_params(
            &locale,
            "portal.library.storage.used",
            &[
                ("used", &crate::ui::format_bytes(used)),
                ("limit", &crate::ui::format_bytes(limit)),
            ],
        );
        let meter = crate::ui::storage_meter(used, Some(limit), &label);
        let tier_block = format!(
            r#"
      <dl class="kv">
        <dt>{}</dt><dd>{}</dd>
        <dt>{}</dt><dd>{}</dd>
      </dl>"#,
            esc(&t(&locale, "portal.library.storage.tier")),
            esc(&tier),
            esc(&t(&locale, "portal.library.storage.record_limit")),
            esc(&crate::ui::format_bytes(state.config.max_record_bytes as i64)),
        );
        (meter, tier_block)
    } else {
        let label = t_params(
            &locale,
            "portal.library.storage.org_preview",
            &[("used", &crate::ui::format_bytes(used))],
        );
        (
            crate::ui::storage_meter(used, None, &label),
            format!(
                r#"<p class="card-muted">{}</p>"#,
                esc(&t(&locale, "portal.library.storage.org_billing_hint"))
            ),
        )
    };
    let body = format!(
        r#"
  <div class="card">
    <div class="card-header"><h2>{title}</h2></div>
    <div class="card-body">
      {meter}
      <dl class="kv" style="margin-top:16px;">
        <dt>{records}</dt><dd>{record_count}</dd>
        <dt>{bytes}</dt><dd>{used}</dd>
      </dl>
      {tier_block}
    </div>
  </div>
  <p style="margin-top:12px;"><a class="btn" href="{base}/ui/libraries/{library_id}/">{back}</a></p>"#,
        title = esc(&t(&locale, "portal.library.storage.title")),
        meter = meter,
        records = esc(&t(&locale, "portal.library.storage.records")),
        record_count = record_count,
        bytes = esc(&t(&locale, "portal.library.storage.bytes")),
        used = esc(&crate::ui::format_bytes(used)),
        tier_block = tier_block,
        base = esc(&base),
        library_id = esc(&library_id),
        back = esc(&t(&locale, "common.back")),
    );
    let lib_name = lib["name"].as_str().unwrap_or(&library_id).to_owned();
    let breadcrumb = crate::ui::breadcrumb(&[
        (t(&locale, "nav.libraries"), Some(format!("{base}/ui/libraries/"))),
        (lib_name.clone(), Some(format!("{base}/ui/libraries/{library_id}/"))),
        (t(&locale, "portal.library.storage.title"), None),
    ]);
    let page = crate::ui::Page::new(t(&locale, "portal.library.storage.title"), body)
        .subtitle(lib_name)
        .active("libraries")
        .user(actor_line(&actor, &locale), actor.is_admin)
        .breadcrumb(breadcrumb);
    ui_render(&state, &headers, &params, page)
}

pub async fn ui_library_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect(&format!("/auth/login?next=/ui/libraries/{library_id}/settings/")));
    }
    if !crate::server::can_maintain(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    let library = repo::library(&state.db, &library_id).await?
        .ok_or_else(|| ApiError::not_found("library not found"))?;
    Ok(ui_page("Library settings", Some(&actor), &format!(
        r#"<div class="card"><form method="post" action="/ui/libraries/{}/settings/">
<p><label>Write buffer hours <input type="number" name="write_buffer_hours" min="0" max="168" value="{}"></label></p>
<p><button type="submit">Save</button></p></form></div>"#,
        esc(&library_id),
        library["write_buffer_hours"].as_i64().unwrap_or(24)
    )).into_response())
}

#[derive(Deserialize)]
pub struct BufferForm {
    write_buffer_hours: i64,
}

pub async fn ui_library_settings_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(library_id): Path<String>,
    axum::extract::Form(form): axum::extract::Form<BufferForm>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    if !crate::server::can_maintain(&state, &actor, &library_id).await? {
        return Err(ApiError::not_found("library not found"));
    }
    repo::set_write_buffer_hours(&state.db, &library_id, form.write_buffer_hours.clamp(0, 168)).await?;
    Ok(crate::server::redirect_status(&format!("/ui/libraries/{library_id}/settings/"), StatusCode::SEE_OTHER))
}

// ------------------------------------------------------------- record UI ops

#[derive(Deserialize)]
pub struct RecordEditForm {
    problem: String,
    outcome: String,
    result_summary: String,
}

pub async fn ui_record_edit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(record_id): Path<String>,
    axum::extract::Form(form): axum::extract::Form<RecordEditForm>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    let record = sqlx::query(&state.db.sql("SELECT library_id,created_by,status FROM records WHERE id=?"))
        .bind(&record_id).fetch_optional(&state.db.pool).await?
        .ok_or_else(|| ApiError::not_found("record not found"))?;
    if record.try_get::<Option<String>, _>("created_by").ok().flatten().as_deref() != Some(actor.principal_id.as_str()) {
        return Err(ApiError::forbidden("only the record owner may edit"));
    }
    sqlx::query(&state.db.sql("UPDATE records SET problem=?,outcome=?,result_summary=? WHERE id=?"))
        .bind(&form.problem).bind(&form.outcome).bind(&form.result_summary).bind(&record_id)
        .execute(&state.db.pool).await?;
    Ok(crate::server::redirect_status(&format!("/ui/records/{record_id}/"), StatusCode::SEE_OTHER))
}

pub async fn ui_record_publish(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(record_id): Path<String>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    sqlx::query(&state.db.sql("UPDATE records SET status='active',publish_at=NULL WHERE id=? AND created_by=?"))
        .bind(&record_id).bind(&actor.principal_id).execute(&state.db.pool).await?;
    Ok(crate::server::redirect_status(&format!("/ui/records/{record_id}/"), StatusCode::SEE_OTHER))
}

pub async fn ui_record_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(record_id): Path<String>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    let row = sqlx::query(&state.db.sql("SELECT library_id,created_by FROM records WHERE id=?"))
        .bind(&record_id).fetch_optional(&state.db.pool).await?;
    let Some(row) = row else { return Ok(redirect("/ui/libraries/")); };
    if row.try_get::<Option<String>, _>("created_by").ok().flatten().as_deref() != Some(actor.principal_id.as_str()) {
        return Err(ApiError::forbidden("only the record owner may delete"));
    }
    sqlx::query(&state.db.sql("DELETE FROM records WHERE id=?"))
        .bind(&record_id).execute(&state.db.pool).await?;
    sqlx::query(&state.db.sql("DELETE FROM record_search_index WHERE record_id=?"))
        .bind(&record_id).execute(&state.db.pool).await?;
    let library_id: String = row.try_get("library_id")?;
    sqlx::query(&state.db.sql(
        "INSERT INTO record_deletions(record_id,library_id,deleted_by,deleted_at) VALUES (?,?,?,?)
         ON CONFLICT(record_id) DO UPDATE SET deleted_by=excluded.deleted_by, deleted_at=excluded.deleted_at",
    )).bind(&record_id).bind(&library_id).bind(&actor.principal_id).bind(Utc::now().to_rfc3339())
    .execute(&state.db.pool).await?;
    Ok(crate::server::redirect_status(&format!("/ui/libraries/{library_id}/"), StatusCode::SEE_OTHER))
}

#[derive(Deserialize)]
pub struct FeedbackForm {
    vote: String,
}

pub async fn ui_record_feedback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(record_id): Path<String>,
    axum::extract::Form(form): axum::extract::Form<FeedbackForm>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    let stamp = now();
    match form.vote.as_str() {
        "clear" => {
            sqlx::query(&state.db.sql("DELETE FROM record_feedback WHERE record_id=? AND principal_id=?"))
                .bind(&record_id).bind(&actor.principal_id).execute(&state.db.pool).await?;
        }
        "up" | "down" => {
            let vote = if form.vote == "up" { 1 } else { -1 };
            sqlx::query(&state.db.sql(
                "INSERT INTO record_feedback(record_id,principal_id,vote,created_at,updated_at)
                 VALUES (?,?,?,?,?) ON CONFLICT(record_id,principal_id) DO UPDATE SET vote=excluded.vote,updated_at=excluded.updated_at",
            )).bind(&record_id).bind(&actor.principal_id).bind(vote).bind(&stamp).bind(&stamp)
            .execute(&state.db.pool).await?;
        }
        _ => return Err(ApiError::bad_request("vote must be up, down or clear")),
    }
    Ok(crate::server::redirect_status(&format!("/ui/records/{record_id}/"), StatusCode::SEE_OTHER))
}

// ---------------------------------------------------------------- keys UI

pub async fn ui_keys_list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if let Some(response) = needs_owner_response(&state).await { return Ok(response); }
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect("/auth/login?next=/ui/keys/"));
    }
    repo::ensure_personal_library(&state.db, &actor.principal_id, &actor.display_name, None).await?;
    let keys = repo::list_api_keys(&state.db, &state.config, &actor.principal_id).await?;
    let mut body = String::from(r#"<div class="card"><table><thead><tr><th>Label</th><th>Prefix</th><th>Grants</th><th>Created</th><th></th></tr></thead><tbody>"#);
    for key in keys {
        let key_id = key["key_id"].as_str().unwrap_or_default();
        let grants = key["grants"].as_array().map(|grants| grants.iter().filter_map(|g| {
            Some(format!("{}({})", g["library_id"].as_str()?, g["role"].as_str()?))
        }).collect::<Vec<_>>().join(", ")).unwrap_or_default();
        body.push_str(&format!(
            r#"<tr><td><a href="/ui/keys/{}">{}</a></td><td><code>{}</code></td><td>{}</td><td>{}</td><td><form method="post" action="/ui/keys/{}/delete"><button type="submit" class="btn sm danger">Delete</button></form></td></tr>"#,
            esc(key_id),
            esc(key["label"].as_str().unwrap_or(key_id)),
            esc(key["key_prefix"].as_str().unwrap_or("")),
            esc(&grants),
            esc(key["created_at"].as_str().unwrap_or("")),
            esc(key_id)
        ));
    }
    body.push_str(&format!(
        r#"</tbody></table><form method="post" action="/ui/keys/create"><p><label>Label <input name="label" value="my-laptop-agent" maxlength="120"></label> <button type="submit">Create key</button></p></form><p><a href="/ui/me/">Back</a></p></div>"#
    ));
    Ok(ui_page("API keys", Some(&actor), &body).into_response())
}

#[derive(Deserialize)]
pub struct CreateKeyForm {
    label: String,
    #[serde(default)]
    grant_personal: Option<String>,
    #[serde(default)]
    grant_community: Option<String>,
    #[serde(default)]
    billing_org_id: Option<String>,
}

pub async fn ui_keys_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Form(form): axum::extract::Form<CreateKeyForm>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    let personal = repo::ensure_personal_library(
        &state.db,
        &actor.principal_id,
        &actor.display_name,
        None,
    )
    .await?;
    let personal_library = personal["library_id"].as_str().unwrap_or_default();
    let mut grants = Vec::new();
    let personal_role = form
        .grant_personal
        .as_deref()
        .unwrap_or("writer")
        .to_ascii_lowercase();
    let community_role = form
        .grant_community
        .as_deref()
        .unwrap_or("writer")
        .to_ascii_lowercase();
    if personal_role != "none" {
        grants.push((personal_library.to_owned(), personal_role));
    }
    if community_role != "none" {
        grants.push((
            crate::schema::DEFAULT_LIBRARY_ID.to_owned(),
            community_role,
        ));
    }
    let created = crate::server::create_key_with_context(
        &state,
        &actor,
        &form.label,
        Some(grants),
        form.billing_org_id.as_deref(),
    )
    .await?;
    let key_id = created["key_id"].as_str().unwrap_or_default();
    Ok(crate::server::redirect_status(
        &format!("/ui/keys/{key_id}?saved=1"),
        StatusCode::SEE_OTHER,
    ))
}

#[derive(Deserialize)]
pub struct EditKeyForm {
    label: String,
}

pub async fn ui_keys_edit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key_id): Path<String>,
    axum::extract::Form(form): axum::extract::Form<EditKeyForm>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    repo::update_key(&state.db, &state.config, &actor.principal_id, &key_id, Some(&form.label), None).await?;
    Ok(redirect(&format!("/ui/keys/{key_id}")))
}

pub async fn ui_keys_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key_id): Path<String>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    repo::delete_api_key(&state.db, &actor.principal_id, &key_id).await?;
    Ok(crate::server::redirect_status("/ui/keys/", StatusCode::SEE_OTHER))
}

pub async fn ui_keys_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key_id): Path<String>,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect(&format!("/auth/login?next=/ui/keys/{key_id}")));
    }
    let key = repo::public_key(&state.db, &state.config, &key_id).await?
        .filter(|key| key["key_id"].as_str() == Some(key_id.as_str()))
        .ok_or_else(|| ApiError::not_found("key not found"))?;
    let plaintext = key["plaintext_key"].as_str().unwrap_or("(unavailable)");
    Ok(ui_page("API key", Some(&actor), &format!(
        r#"<div class="card"><p><code>{}</code></p><form method="post" action="/ui/keys/{}/edit"><p><label>Label <input name="label" value="{}" maxlength="120"></label> <button type="submit">Save</button></p></form><form method="post" action="/ui/keys/{}/delete"><button type="submit" class="btn danger">Delete</button></form><p><a href="/ui/keys/">Back</a></p></div>"#,
        esc(plaintext),
        esc(&key_id),
        esc(key["label"].as_str().unwrap_or("")),
        esc(&key_id)
    )).into_response())
}


async fn needs_owner_response(state: &AppState) -> Option<Response> {
    if state.config.local_auth_enabled()
        && repo::count_local_accounts(&state.db).await.unwrap_or(0) == 0
    {
        return Some(redirect("/ui/setup/"));
    }
    None
}

// ------------------------------------------------------------------ setup UI

pub async fn ui_setup_page(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !state.config.local_auth_enabled() {
        return Ok(redirect("/ui/home/"));
    }
    let status = repo::checklist_status(&state.db, &state.config).await?;
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if status["state"] == "steady" {
        return Ok(redirect("/ui/home/"));
    }
    let mut body = String::new();
    if status["state"] == "needs_owner" {
        body.push_str(r#"<div class="card"><h2>Create the first administrator</h2><p class="muted">This is a fresh self-hosted instance.</p><form method="post" action="/auth/register"><input type="hidden" name="next" value="/ui/setup/">"#);
        body.push_str(r#"<p><label>Username <input name="username" minlength="2" maxlength="32" required></label></p><p><label>Display name <input name="display_name" maxlength="32"></label></p><p><label>Password <input id="setup-password" type="password" name="password" minlength="8" maxlength="200" required></label> <button type="button" class="password-toggle" onclick="ma3TogglePassword('setup-password')">show</button></p><p><label>Confirm password <input type="password" name="password_confirm" minlength="8" maxlength="200" required></label></p><script>function ma3TogglePassword(id){var el=document.getElementById(id);el.type=el.type==='password'?'text':'password';}</script>"#);
        body.push_str(r#"<p><button type="submit">Create administrator</button></p></form></div>"#);
    } else {
        let checks = [
            ("Administrator exists", status["admin_exists"].as_bool().unwrap_or(false)),
            ("Admin API key created", status["has_admin_key"].as_bool().unwrap_or(false)),
            ("Registration policy handled", status["registration_handled"].as_bool().unwrap_or(false)),
        ];
        body.push_str("<div class=\"card\"><h2>Guided setup</h2><ul>");
        for (label, done) in checks {
            body.push_str(&format!("<li>{} {}</li>", if done { "☑" } else { "☐" }, esc(label)));
        }
        body.push_str("</ul><p><a class=\"btn\" href=\"/ui/keys/\">Create API Key</a></p>");
        if !status["registration_handled"].as_bool().unwrap_or(false) {
            body.push_str(r#"<form method="post" action="/ui/setup/registration" style="display:inline;"><input type="hidden" name="open" value="0"><button type="submit">Close registration</button></form> "#);
            body.push_str(r#"<form method="post" action="/ui/setup/registration-ack" style="display:inline;"><button type="submit">Keep registration open</button></form>"#);
        }
        body.push_str(r#"<form method="post" action="/ui/setup/complete" style="margin-top:16px;"><button type="submit" class="btn primary">Finish setup</button></form></div>"#);
    }
    let actor_ref = actor.is_authenticated().then_some(&actor);
    Ok(crate::server::page("Setup", &body, actor_ref).into_response())
}

#[derive(Deserialize)]
pub struct SetupRegistrationForm {
    #[serde(default)]
    open: Option<String>,
}

pub async fn ui_setup_registration(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Form(form): axum::extract::Form<SetupRegistrationForm>,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    if !actor.is_admin {
        return Ok(redirect("/ui/setup/?error=admin%20required"));
    }
    assert_mutating_auth(&state, &headers, &actor)?;
    let open = form
        .open
        .as_deref()
        .is_some_and(|value| matches!(value.trim(), "1" | "true" | "yes" | "on"));
    crate::schema::set_setting(
        &state.db,
        "local_registration_open",
        if open { "true" } else { "false" },
    )
    .await?;
    if !open && repo::registration_ack(&state.db).await?.as_deref() == Some("keep_open") {
        crate::schema::delete_setting(&state.db, "setup_registration_ack").await?;
    }
    Ok(crate::server::redirect_status(if open { "/ui/setup/?ok=registration%20opened" } else { "/ui/setup/?ok=registration%20closed" }, StatusCode::SEE_OTHER))
}

pub async fn ui_setup_registration_ack(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    if !actor.is_admin {
        return Ok(redirect("/ui/setup/?error=admin%20required"));
    }
    assert_mutating_auth(&state, &headers, &actor)?;
    if repo::is_registration_open(&state.db, &state.config).await? {
        crate::schema::set_setting(&state.db, "setup_registration_ack", "keep_open").await?;
    }
    Ok(crate::server::redirect_status("/ui/setup/?ok=kept%20registration%20open", StatusCode::SEE_OTHER))
}

pub async fn ui_setup_complete(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let actor = require_actor(&state, &headers).await?;
    if !actor.is_admin {
        return Ok(redirect("/ui/setup/?error=admin%20required"));
    }
    assert_mutating_auth(&state, &headers, &actor)?;
    let status = repo::checklist_status(&state.db, &state.config).await?;
    if status["checklist_ready"] == Value::Bool(true) {
        crate::schema::set_setting(&state.db, "setup_complete", "1").await?;
        return Ok(crate::server::redirect_status("/ui/home/", StatusCode::SEE_OTHER));
    }
    Ok(crate::server::redirect_status("/ui/setup/?error=checklist%20incomplete", StatusCode::SEE_OTHER))
}

// ---------------------------------------------------------------- billing UI

async fn stripe_client(_state: &AppState) -> Result<reqwest::Client, ApiError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|error| ApiError::internal(error))
}

fn stripe_error_code(text: &str) -> String {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .and_then(|error| {
                    error
                        .get("code")
                        .or_else(|| error.get("type"))
                        .and_then(Value::as_str)
                })
                .map(str::to_owned)
        })
        .filter(|code| {
            !code.is_empty()
                && code.len() <= 80
                && code
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        })
        .unwrap_or_else(|| "stripe_error".to_owned())
}

async fn stripe_post(
    state: &AppState,
    path: &str,
    form: &[(String, String)],
) -> Result<Value, ApiError> {
    if state.config.billing_provider != "stripe" {
        return Err(ApiError::not_found("not found"));
    }
    if state.config.stripe_secret_key.is_empty() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "stripe not configured",
        ));
    }
    let base = state.config.stripe_api_base_url.trim_end_matches('/');
    let url = format!("{base}/{}", path.trim_start_matches('/'));
    let response = stripe_client(state)
        .await?
        .post(url)
        .bearer_auth(&state.config.stripe_secret_key)
        .form(form)
        .send()
        .await
        .map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "stripe request failed"))?;
    let status = response.status();
    let request_id = response
        .headers()
        .get("request-id")
        .or_else(|| response.headers().get("x-request-id"))
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        let code = stripe_error_code(&text);
        if let Some(request_id) = request_id {
            tracing::warn!(status = status.as_u16(), code = %code, request_id = %request_id, "stripe API error");
        } else {
            tracing::warn!(status = status.as_u16(), code = %code, "stripe API error");
        }
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            format!("stripe request failed ({code})"),
        ));
    }
    serde_json::from_str(&text)
        .map_err(|_| ApiError::new(StatusCode::BAD_GATEWAY, "invalid stripe response"))
}

fn checkout_form(
    ba_id: &str,
    plan_code: &str,
    price: &str,
    success_url: &str,
    cancel_url: &str,
    customer: Option<&str>,
) -> Vec<(String, String)> {
    let mut form = vec![
        ("mode".to_owned(), "subscription".to_owned()),
        ("client_reference_id".to_owned(), ba_id.to_owned()),
        (
            "metadata[billing_account_id]".to_owned(),
            ba_id.to_owned(),
        ),
        ("metadata[plan_code]".to_owned(), plan_code.to_owned()),
        ("line_items[0][price]".to_owned(), price.to_owned()),
        ("line_items[0][quantity]".to_owned(), "1".to_owned()),
        ("success_url".to_owned(), success_url.to_owned()),
        ("cancel_url".to_owned(), cancel_url.to_owned()),
        ("payment_method_types[0]".to_owned(), "card".to_owned()),
        ("payment_method_types[1]".to_owned(), "link".to_owned()),
    ];
    if let Some(customer) = customer.filter(|value| !value.is_empty()) {
        form.push(("customer".to_owned(), customer.to_owned()));
    }
    form
}

async fn checkout_url(
    state: &AppState,
    ba_id: &str,
    plan_code: &str,
    success_url: &str,
    cancel_url: &str,
) -> Result<String, ApiError> {
    if state.config.billing_provider != "stripe" {
        return Err(ApiError::not_found("not found"));
    }
    let account = billing_account(state, ba_id)
        .await?
        .ok_or_else(|| ApiError::not_found(json!({"error":"billing_account_not_found"})))?;
    let price = match plan_code {
        "pro" => state.config.stripe_price_pro.clone(),
        "team" => state.config.stripe_price_team.clone(),
        _ => {
            return Err(ApiError::bad_request(
                json!({"error":"unsupported_plan"}),
            ));
        }
    };
    if price.is_empty() {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error":"stripe_price_missing"}),
        ));
    }
    let customer = account["provider_customer_id"].as_str();
    let form = checkout_form(ba_id, plan_code, &price, success_url, cancel_url, customer);
    let session = stripe_post(state, "checkout/sessions", &form).await?;
    session["url"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_GATEWAY, "stripe checkout missing url"))
}

fn billing_body(
    state: &AppState,
    summary: &Value,
    upgrade_action: &str,
    show_portal: bool,
    checkout: Option<&str>,
    locale: &str,
) -> String {
    let title = t(locale, "nav.billing");
    let banner = if summary["status"].as_str() == Some("past_due") {
        format!(
            r#"<div id="past-due-banner" class="alert warning">{}</div>"#,
            esc(&t(locale, "billing.past_due"))
        )
    } else {
        String::new()
    };
    let mut cta = String::new();
    match checkout {
        Some("success") => {
            cta.push_str(&format!(
                r#"<div class="alert info" id="checkout-pending">{}</div>"#,
                esc(&t(locale, "billing.checkout_pending"))
            ));
        }
        Some("cancel") => {
            cta.push_str(&format!(
                r#"<div class="alert warning">{}</div>"#,
                esc(&t(locale, "billing.checkout_cancel"))
            ));
        }
        _ => {}
    }
    if state.config.billing_provider == "stripe" {
        let plan = summary["plan_code"].as_str().unwrap_or_default();
        let is_org_upgrade = upgrade_action.contains("/ui/orgs/");
        let show_upgrade = (!is_org_upgrade && plan == "free")
            || (is_org_upgrade && matches!(plan, "team_stub" | "free"));
        if show_upgrade {
            cta.push_str(&format!(
                r#"<form method="post" action="{}" style="margin-top:12px;"><button type="submit" class="btn primary">{}</button></form>"#,
                esc(upgrade_action),
                esc(&t(locale, "billing.upgrade"))
            ));
        }
        if show_portal
            && summary["provider_customer_id"]
                .as_str()
                .is_some_and(|value| !value.is_empty())
        {
            cta.push_str(&format!(
                r#"<p style="margin-top:12px;"><a class="btn" href="/ui/billing/portal">{}</a></p>"#,
                esc(&t(locale, "billing.manage_subscription"))
            ));
        }
    } else {
        cta.push_str(&format!(
            "<p>{}</p>",
            esc(&t(locale, "billing.coming_soon"))
        ));
    }
    format!(
        r#"
      {banner}
      <div class="card"><div class="card-header"><h2>{title}</h2></div>
      <div class="card-body">
        <p>{plan_label}: {plan}</p>
        <p>{reads_label}: {reads_used} / {reads_limit}</p>
        <p>{storage_label}: {storage_used} / {storage_limit}</p>
        {cta}
      </div></div>"#,
        banner = banner,
        title = esc(&title),
        plan_label = esc(&t(locale, "billing.plan")),
        plan = esc(summary["plan_code"].as_str().unwrap_or("free")),
        reads_label = esc(&t(locale, "billing.reads")),
        reads_used = summary["read_units"]["used"],
        reads_limit = summary["read_units"]["limit"],
        storage_label = esc(&t(locale, "billing.storage")),
        storage_used = summary["storage"]["used"],
        storage_limit = summary["storage"]["limit"],
        cta = cta,
    )
}

pub async fn ui_billing(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect("/auth/login?next=/ui/billing/"));
    }
    let locale = crate::ui::resolve_locale(&headers, &params);
    let ba = personal_billing_account(&state, &actor).await?;
    let summary = billing_summary(&state, &ba).await?;
    let body = billing_body(
        &state,
        &summary,
        "/ui/billing/upgrade",
        true,
        params.get("checkout").map(String::as_str),
        &locale,
    );
    let page = crate::ui::Page::new(t(&locale, "nav.billing"), body)
        .subtitle(t(&locale, "billing.subtitle"))
        .active("billing")
        .user(actor_line(&actor, &locale), actor.is_admin);
    ui_render(&state, &headers, &params, page)
}

pub async fn ui_org_billing(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect(&format!("/auth/login?next=/ui/orgs/{org_id}/billing/")));
    }
    assert_org_admin(&state, &org_id, &actor.principal_id).await?;
    let locale = crate::ui::resolve_locale(&headers, &params);
    let org = org_row(&state, &org_id)
        .await?
        .ok_or_else(|| ApiError::not_found("organization not found"))?;
    let ba = org["billing_account_id"]
        .as_str()
        .filter(|id| id.starts_with("ba_"))
        .map(str::to_owned)
        .unwrap_or(
            repo::ensure_org_billing_account(
                &state.db,
                &org_id,
                if org["kind"] == "team" { "team_stub" } else { "free" },
            )
            .await?,
        );
    let summary = billing_summary(&state, &ba).await?;
    let body = billing_body(
        &state,
        &summary,
        &format!("/ui/orgs/{org_id}/billing/upgrade"),
        false,
        params.get("checkout").map(String::as_str),
        &locale,
    );
    let mut body = body;
    body.push_str(&format!(
        r#"<p><a href="/ui/orgs/{}/">{}</a></p>"#,
        esc(&org_id),
        esc(&t(&locale, "common.back"))
    ));
    let page = crate::ui::Page::new(t(&locale, "nav.billing"), body)
        .subtitle(t(&locale, "billing.subtitle"))
        .active("billing")
        .user(actor_line(&actor, &locale), actor.is_admin);
    ui_render(&state, &headers, &params, page)
}

pub async fn ui_billing_upgrade(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if state.config.billing_provider != "stripe" {
        return Err(ApiError::not_found("not found"));
    }
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect("/auth/login?next=/ui/billing/upgrade"));
    }
    assert_mutating_auth(&state, &headers, &actor)?;
    let ba = personal_billing_account(&state, &actor).await?;
    let base = state.config.public_base_url.as_ref().map(|u| u.as_str().trim_end_matches('/').to_owned()).unwrap_or_else(|| "http://127.0.0.1:8000".to_owned());
    let url = checkout_url(&state, &ba, "pro", &format!("{base}/ui/billing/?checkout=success"), &format!("{base}/ui/billing/?checkout=cancel")).await?;
    Ok(crate::server::redirect_status(&url, StatusCode::SEE_OTHER))
}

pub async fn ui_org_billing_upgrade(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<String>,
) -> Result<Response, ApiError> {
    if state.config.billing_provider != "stripe" {
        return Err(ApiError::not_found("not found"));
    }
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect(&format!(
            "/auth/login?next=/ui/orgs/{org_id}/billing/upgrade"
        )));
    }
    assert_mutating_auth(&state, &headers, &actor)?;
    assert_org_admin(&state, &org_id, &actor.principal_id).await?;
    let org = org_row(&state, &org_id).await?
        .ok_or_else(|| ApiError::not_found("organization not found"))?;
    let ba = org["billing_account_id"].as_str()
        .filter(|id| id.starts_with("ba_"))
        .map(str::to_owned)
        .unwrap_or(repo::ensure_org_billing_account(&state.db, &org_id, "team_stub").await?);
    let base = state.config.public_base_url.as_ref().map(|u| u.as_str().trim_end_matches('/').to_owned()).unwrap_or_else(|| "http://127.0.0.1:8000".to_owned());
    let url = checkout_url(&state, &ba, "team", &format!("{base}/ui/orgs/{org_id}/billing/?checkout=success"), &format!("{base}/ui/orgs/{org_id}/billing/?checkout=cancel")).await?;
    Ok(crate::server::redirect_status(&url, StatusCode::SEE_OTHER))
}

pub async fn ui_billing_portal(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if state.config.billing_provider != "stripe" {
        return Err(ApiError::not_found("not found"));
    }
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        return Ok(redirect("/auth/login?next=/ui/billing/portal"));
    }
    let ba = personal_billing_account(&state, &actor).await?;
    let account = billing_account(&state, &ba)
        .await?
        .ok_or_else(|| ApiError::not_found("billing account not found"))?;
    let customer = account["provider_customer_id"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::bad_request("billing account is not linked to Stripe"))?
        .to_owned();
    let base = state.config.public_base_url.as_ref().map(|u| u.as_str().trim_end_matches('/').to_owned()).unwrap_or_else(|| "http://127.0.0.1:8000".to_owned());
    let form = vec![
        ("customer".to_owned(), customer),
        ("return_url".to_owned(), format!("{base}/ui/billing/")),
    ];
    let session = stripe_post(&state, "billing_portal/sessions", &form).await?;
    let url = session["url"].as_str().ok_or_else(|| ApiError::new(StatusCode::BAD_GATEWAY, "Stripe portal missing url"))?;
    Ok(crate::server::redirect_status(url, StatusCode::SEE_OTHER))
}

// ------------------------------------------------------- observatory UI pages

async fn observatory_admin(state: &AppState, headers: &HeaderMap) -> Result<Actor, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, headers).await?;
    if !state.config.portal_auth_enabled() {
        return Ok(actor);
    }
    if !actor.is_authenticated() {
        return Err(ApiError::unauthorized("authentication required"));
    }
    if !actor.is_admin {
        return Err(ApiError::forbidden("administrator access required"));
    }
    Ok(actor)
}

async fn system_stats(state: &AppState) -> Result<Value, ApiError> {
    let organizations = sqlx::query(&state.db.sql("SELECT id,name FROM organizations ORDER BY name"))
        .fetch_all(&state.db.pool)
        .await?
        .into_iter()
        .map(|row| json!({
            "id": row.try_get::<String,_>("id").unwrap_or_default(),
            "name": row.try_get::<String,_>("name").unwrap_or_default(),
        }))
        .collect::<Vec<Value>>();
    let libraries = sqlx::query(&state.db.sql(
        "SELECT id,org_id,name,visibility FROM libraries ORDER BY name",
    ))
    .fetch_all(&state.db.pool)
    .await?
    .into_iter()
    .map(|row| json!({
        "id": row.try_get::<String,_>("id").unwrap_or_default(),
        "org_id": row.try_get::<String,_>("org_id").unwrap_or_default(),
        "name": row.try_get::<String,_>("name").unwrap_or_default(),
        "visibility": row.try_get::<String,_>("visibility").unwrap_or_default(),
    }))
    .collect::<Vec<Value>>();
    let cases: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cases")
        .fetch_one(&state.db.pool)
        .await
        .unwrap_or(0);
    let users_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM principals")
        .fetch_one(&state.db.pool)
        .await
        .unwrap_or(0);
    let users = sqlx::query(
        "SELECT id,kind,display_name,created_at FROM principals ORDER BY created_at DESC LIMIT 50",
    )
    .fetch_all(&state.db.pool)
    .await?
    .into_iter()
    .map(|row| json!({
        "id": row.try_get::<String,_>("id").unwrap_or_default(),
        "kind": row.try_get::<String,_>("kind").unwrap_or_default(),
        "display_name": row.try_get::<String,_>("display_name").unwrap_or_default(),
        "created_at": row.try_get::<String,_>("created_at").unwrap_or_default(),
    }))
    .collect::<Vec<Value>>();
    let status_rows = sqlx::query(&state.db.sql(
        "SELECT status,COUNT(*) AS c FROM records GROUP BY status",
    ))
    .fetch_all(&state.db.pool)
    .await?;
    let mut by_status = serde_json::Map::new();
    let mut total_records = 0i64;
    for row in status_rows {
        let count = row.try_get::<i64, _>("c").unwrap_or(0);
        total_records += count;
        by_status.insert(
            row.try_get::<String, _>("status").unwrap_or_default(),
            json!(count),
        );
    }
    let by_outcome = sqlx::query(&state.db.sql(
        "SELECT outcome,COUNT(*) AS c FROM records GROUP BY outcome ORDER BY c DESC,outcome",
    ))
    .fetch_all(&state.db.pool)
    .await?
    .into_iter()
    .map(|row| json!({
        "outcome": row.try_get::<String,_>("outcome").unwrap_or_default(),
        "count": row.try_get::<i64,_>("c").unwrap_or(0),
    }))
    .collect::<Vec<Value>>();
    let task_expr = if state.config.database_backend() == "postgresql" {
        "COALESCE(payload_json->>'task_type','unknown')"
    } else {
        "COALESCE(json_extract(payload_json,'$.task_type'),'unknown')"
    };
    let by_task_type = sqlx::query(&state.db.sql(&format!(
        "SELECT {task_expr} AS task_type,COUNT(*) AS c FROM records GROUP BY 1 ORDER BY c DESC,task_type"
    )))
    .fetch_all(&state.db.pool)
    .await?
    .into_iter()
    .map(|row| json!({
        "task_type": row.try_get::<String,_>("task_type").unwrap_or_default(),
        "count": row.try_get::<i64,_>("c").unwrap_or(0),
    }))
    .collect::<Vec<Value>>();
    let lib_record_rows = sqlx::query(&state.db.sql(
        "SELECT library_id,status,COUNT(*) AS c FROM records GROUP BY library_id,status",
    ))
    .fetch_all(&state.db.pool)
    .await?;
    let lib_case_rows = sqlx::query(&state.db.sql(
        "SELECT library_id,COUNT(*) AS c FROM cases GROUP BY library_id",
    ))
    .fetch_all(&state.db.pool)
    .await?;
    let org_names: HashMap<String, String> = organizations
        .iter()
        .filter_map(|org| {
            Some((
                org["id"].as_str()?.to_owned(),
                org["name"].as_str()?.to_owned(),
            ))
        })
        .collect();
    let mut lib_records: HashMap<String, HashMap<String, i64>> = HashMap::new();
    for row in lib_record_rows {
        let library_id: String = row.try_get("library_id").unwrap_or_default();
        let status: String = row.try_get("status").unwrap_or_default();
        let count: i64 = row.try_get("c").unwrap_or(0);
        lib_records
            .entry(library_id)
            .or_default()
            .insert(status, count);
    }
    let mut lib_cases: HashMap<String, i64> = HashMap::new();
    for row in lib_case_rows {
        lib_cases.insert(
            row.try_get::<String, _>("library_id").unwrap_or_default(),
            row.try_get::<i64, _>("c").unwrap_or(0),
        );
    }
    let library_items = libraries
        .into_iter()
        .map(|lib| {
            let library_id = lib["id"].as_str().unwrap_or_default().to_owned();
            let records = lib_records.get(&library_id).cloned().unwrap_or_default();
            let total: i64 = records.values().sum();
            let org_id = lib["org_id"].as_str().unwrap_or_default();
            json!({
                "id": lib["id"],
                "org_id": lib["org_id"],
                "name": lib["name"],
                "visibility": lib["visibility"],
                "org_name": org_names.get(org_id).cloned().unwrap_or_else(|| org_id.to_owned()),
                "cases": lib_cases.get(&library_id).copied().unwrap_or(0),
                "records": {"total": total, "by_status": records},
            })
        })
        .collect::<Vec<Value>>();
    let note = if state.config.oidc_configured() {
        "Authing / OIDC 登录用户登记在 principals 表；Agent 使用 API key 不计入。"
    } else {
        "OIDC 用户与 API key 持有者登记在 principals 表；dev_auth 管理员不计入。"
    };
    Ok(json!({
        "organizations": {"count": organizations.len(), "items": organizations},
        "libraries": {"count": library_items.len(), "items": library_items},
        "users": {"count": users_count, "items": users, "note": note},
        "knowledge": {
            "cases": cases,
            "records": {"total": total_records, "by_status": by_status},
            "by_outcome": by_outcome,
            "by_task_type": by_task_type,
        },
    }))
}

fn obs_nav(base: &str, active: &str) -> String {
    let items = [
        ("overview", "概览", format!("{base}/ui/observatory/")),
        ("billing", "付费概况", format!("{base}/ui/observatory/billing/")),
        ("users", "用户 / 付费", format!("{base}/ui/observatory/users/")),
        ("local", "本地账号", format!("{base}/ui/observatory/local-users/")),
        ("orgs", "组织", format!("{base}/ui/observatory/orgs/")),
    ];
    let links = items
        .into_iter()
        .map(|(key, label, href)| {
            let class = if key == active { "btn primary" } else { "btn" };
            format!(r#"<a class="{class}" href="{}">{}</a>"#, esc(&href), esc(label))
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!(r#"<div class="actions" style="margin-bottom:16px;">{links}</div>"#)
}

fn obs_flash(params: &HashMap<String, String>) -> String {
    let ok = params.get("ok").map(|value| value.trim()).unwrap_or_default();
    let error = params
        .get("error")
        .map(|value| value.trim())
        .unwrap_or_default();
    if !error.is_empty() {
        format!(r#"<div class="alert error" style="margin-bottom:12px;">{}</div>"#, esc(error))
    } else if !ok.is_empty() {
        format!(r#"<div class="alert success" style="margin-bottom:12px;">{}</div>"#, esc(ok))
    } else {
        String::new()
    }
}

async fn observatory_page(
    state: &AppState,
    headers: &HeaderMap,
    params: &HashMap<String, String>,
    title: &str,
    subtitle: &str,
    body: String,
) -> Result<Response, ApiError> {
    let locale = crate::ui::resolve_locale(headers, params);
    let actor = auth::resolve_actor(&state.config, &state.db, headers).await?;
    let mut page = crate::ui::Page::new(title, body)
        .subtitle(subtitle)
        .active("observatory");
    if state.config.portal_auth_enabled() {
        page = page.user(actor_line(&actor, &locale), actor.is_admin);
    }
    ui_render(state, headers, params, page)
}

pub async fn ui_observatory(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if !actor.is_authenticated() {
        if repo::count_local_accounts(&state.db).await.unwrap_or(0) == 0
            && state.config.local_auth_enabled()
        {
            return Ok(redirect("/ui/setup/"));
        }
        if !state.config.portal_auth_enabled() {
            // Open read-only LAN/bootstrap mode.
        } else {
            return Ok(redirect("/auth/login?next=/ui/observatory/"));
        }
    }
    if state.config.portal_auth_enabled() && !actor.is_admin {
        let locale = crate::ui::resolve_locale(&headers, &params);
        let base = ui_base(&state, &headers);
        let body = format!(
            r#"<div class="page-403"><h1>403</h1><p>{}</p><a class="btn" href="{base}/ui/me/">{}</a></div>"#,
            esc(if locale == "en-US" {
                "Observatory is available to product administrators only."
            } else {
                "Observatory 仅产品管理员可访问。"
            }),
            esc(if locale == "en-US" { "Back to my page" } else { "返回我的主页" }),
        );
        let page = crate::ui::Page::new("Forbidden", body)
            .minimal()
            .status(StatusCode::FORBIDDEN);
        return ui_render(&state, &headers, &params, page);
    }
    let stats = system_stats(&state).await?;
    let locale = crate::ui::resolve_locale(&headers, &params);
    let base = ui_base(&state, &headers);
    let knowledge = &stats["knowledge"];
    let records = &knowledge["records"];
    let active = records["by_status"]["active"].as_i64().unwrap_or(0);
    let draft = records["by_status"]["draft"].as_i64().unwrap_or(0);
    let invalid = records["by_status"]["invalid"].as_i64().unwrap_or(0);
    let cards = crate::ui::stat_cards(&[
        ("Organizations".to_owned(), stats["organizations"]["count"].to_string(), None),
        ("Libraries".to_owned(), stats["libraries"]["count"].to_string(), None),
        ("Users".to_owned(), stats["users"]["count"].to_string(), None),
        ("Cases".to_owned(), knowledge["cases"].to_string(), None),
        ("Records".to_owned(), records["total"].to_string(), None),
        ("Active".to_owned(), active.to_string(), None),
        ("Draft".to_owned(), draft.to_string(), None),
        ("Invalid".to_owned(), invalid.to_string(), None),
    ]);
    let org_rows: Vec<Vec<String>> = stats["organizations"]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|org| vec![
            org["id"].as_str().unwrap_or_default().to_owned(),
            org["name"].as_str().unwrap_or_default().to_owned(),
        ])
        .collect();
    let lib_rows: Vec<Vec<String>> = stats["libraries"]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|lib| vec![
            lib["id"].as_str().unwrap_or_default().to_owned(),
            lib["name"].as_str().unwrap_or_default().to_owned(),
            lib["org_name"].as_str().unwrap_or_default().to_owned(),
            crate::ui::badge(lib["visibility"].as_str().unwrap_or_default(), "muted"),
            lib["cases"].to_string(),
            lib["records"]["total"].to_string(),
            lib["records"]["by_status"]["active"].as_i64().unwrap_or(0).to_string(),
            lib["records"]["by_status"]["draft"].as_i64().unwrap_or(0).to_string(),
            lib["records"]["by_status"]["invalid"].as_i64().unwrap_or(0).to_string(),
        ])
        .collect();
    let outcome_rows: Vec<Vec<String>> = knowledge["by_outcome"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|item| vec![
            item["outcome"].as_str().unwrap_or_default().to_owned(),
            item["count"].to_string(),
        ])
        .collect();
    let task_rows: Vec<Vec<String>> = knowledge["by_task_type"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|item| vec![
            item["task_type"].as_str().unwrap_or_default().to_owned(),
            item["count"].to_string(),
        ])
        .collect();
    let user_rows: Vec<Vec<String>> = stats["users"]["items"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|user| vec![
            user["id"].as_str().unwrap_or_default().to_owned(),
            user["kind"].as_str().unwrap_or_default().to_owned(),
            user["display_name"].as_str().unwrap_or_default().to_owned(),
            user["created_at"].as_str().unwrap_or_default().to_owned(),
        ])
        .collect();
    let mut pills = vec![format!(
        r#"<span class="pill">DB {}</span>"#,
        esc(state.config.database_backend())
    )];
    pills.push(r#"<span class="pill">local</span>"#.to_owned());
    let actions = format!(
        r#"<a class="btn" href="{base}/ui/observatory/billing/">付费概况</a> <a class="btn" href="{base}/ui/observatory/users/">用户 / 付费</a> <a class="btn" href="{base}/ui/observatory/orgs/">组织</a> <a class="btn" href="{base}/ui/observatory/stats.json">stats.json</a>"#,
        base = esc(&base)
    );
    let body = format!(
        r#"
  <div class="pill-list" style="margin-bottom:16px;">{pills}</div>
  {cards}
  <div class="grid" style="gap:16px;">
    <div class="card">
      <div class="card-header"><h2>Organizations ({org_count})</h2></div>
      <div class="card-body" style="padding:0;">{org_table}</div>
    </div>
    <div class="card">
      <div class="card-header"><h2>Libraries ({lib_count})</h2></div>
      <div class="card-body" style="padding:0;">{lib_table}</div>
    </div>
    <div class="card">
      <div class="card-header"><h2>Users ({user_count})</h2></div>
      <div class="card-body">
        <div class="alert info">{note}</div>
        {user_table}
      </div>
    </div>
    <div class="card">
      <div class="card-header"><h2>知识分布</h2></div>
      <div class="card-body">
        <div class="split">
          <div><h3 style="margin:0 0 8px;font-size:14px;">按 outcome</h3>{outcome_table}</div>
          <div><h3 style="margin:0 0 8px;font-size:14px;">按 task_type</h3>{task_table}</div>
        </div>
      </div>
    </div>
  </div>"#,
        pills = pills.join(" "),
        cards = cards,
        org_count = esc(&stats["organizations"]["count"].to_string()),
        org_table = crate::ui::table(&["ID".to_owned(), "名称".to_owned()], &org_rows, "—"),
        lib_count = esc(&stats["libraries"]["count"].to_string()),
        lib_table = crate::ui::table(
            &[
                "ID".to_owned(),
                "名称".to_owned(),
                "组织".to_owned(),
                "可见性".to_owned(),
                "Cases".to_owned(),
                "Records".to_owned(),
                "Active".to_owned(),
                "Draft".to_owned(),
                "Invalid".to_owned(),
            ],
            &lib_rows,
            "—",
        ),
        user_count = esc(&stats["users"]["count"].to_string()),
        note = esc(stats["users"]["note"].as_str().unwrap_or_default()),
        user_table = crate::ui::table(
            &["ID".to_owned(), "类型".to_owned(), "显示名".to_owned(), "创建时间".to_owned()],
            &user_rows,
            "—",
        ),
        outcome_table = crate::ui::table(&["Outcome".to_owned(), "数量".to_owned()], &outcome_rows, "—"),
        task_table = crate::ui::table(&["Task type".to_owned(), "数量".to_owned()], &task_rows, "—"),
    );
    let mut page = crate::ui::Page::new("Observatory", body)
        .subtitle("系统概览：组织、知识库、用户与知识条目统计（只读）。")
        .active("observatory")
        .actions(actions);
    if state.config.portal_auth_enabled() {
        page = page.user(actor_line(&actor, &locale), actor.is_admin);
    }
    let mut response = ui_render(&state, &headers, &params, page)?;
    if !state.config.portal_auth_enabled()
        && !crate::ui::cookies(&headers).contains_key("ma3_ui_session")
    {
        let cookie = format!(
            "ma3_ui_session={}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000",
            uuid::Uuid::new_v4().simple()
        );
        if let Ok(value) = axum::http::HeaderValue::from_str(&cookie) {
            response
                .headers_mut()
                .append(axum::http::header::SET_COOKIE, value);
        }
    }
    Ok(response)
}

pub async fn ui_observatory_record_redirect(Path(record_id): Path<String>) -> Response {
    crate::server::redirect_status(
        &format!("/ui/records/{record_id}/"),
        StatusCode::MOVED_PERMANENTLY,
    )
}

pub async fn ui_observatory_stats_json(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let actor = auth::resolve_actor(&state.config, &state.db, &headers).await?;
    if state.config.portal_auth_enabled() {
        if !actor.is_authenticated() {
            return Ok((StatusCode::UNAUTHORIZED, Json(json!({"detail":"authentication required"}))).into_response());
        }
        if !actor.is_admin {
            return Ok((StatusCode::FORBIDDEN, Json(json!({"detail":"forbidden"}))).into_response());
        }
    }
    Ok(Json(system_stats(&state).await?).into_response())
}

pub async fn ui_observatory_billing(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let _actor = observatory_admin(&state, &headers).await?;
    let base = ui_base(&state, &headers);
    let env_ids = state.config.paid_principal_ids.clone();
    let db_pro_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM principals WHERE kind='user' AND lower(plan_code)='pro'")
            .fetch_one(&state.db.pool)
            .await
            .unwrap_or(0);
    let orgs = sqlx::query(&state.db.sql(
        "SELECT id,name,kind,billing_account_id FROM organizations ORDER BY kind,name",
    ))
    .fetch_all(&state.db.pool)
    .await?;
    let org_count = orgs.len();
    let team_org_count = orgs
        .iter()
        .filter(|row| row.try_get::<String, _>("kind").ok().as_deref() == Some("team"))
        .count();
    let personal_org_count = orgs
        .iter()
        .filter(|row| row.try_get::<String, _>("kind").ok().as_deref() == Some("personal"))
        .count();
    let orgs_with_plan_label = orgs
        .iter()
        .filter(|row| {
            row.try_get::<Option<String>, _>("billing_account_id")
                .ok()
                .flatten()
                .is_some_and(|value| value.starts_with("plan:"))
        })
        .count();
    let cards = crate::ui::stat_cards(&[
        ("DB Pro 用户".to_owned(), db_pro_count.to_string(), None),
        ("Env 白名单".to_owned(), env_ids.len().to_string(), None),
        ("组织总数".to_owned(), org_count.to_string(), None),
        ("Team 组织".to_owned(), team_org_count.to_string(), None),
        ("Personal 组织".to_owned(), personal_org_count.to_string(), None),
        ("带 plan 标签".to_owned(), orgs_with_plan_label.to_string(), None),
    ]);
    let env_rows: Vec<Vec<String>> = if env_ids.is_empty() {
        vec![vec!["—".to_owned(), "（未配置 MA3_PAID_PRINCIPAL_IDS）".to_owned()]]
    } else {
        env_ids
            .iter()
            .map(|pid| vec![pid.clone(), crate::ui::badge("env", "muted")])
            .collect()
    };
    let linked = sqlx::query(&state.db.sql(
        "SELECT id,plan_code,status,provider_subscription_id,provider_customer_id
         FROM billing_accounts
         WHERE provider_subscription_id IS NOT NULL AND provider_subscription_id <> ''
         ORDER BY id LIMIT 200",
    ))
    .fetch_all(&state.db.pool)
    .await?;
    let reconcile_rows: Vec<Vec<String>> = linked
        .iter()
        .map(|row| vec![
            format!(
                "<code>{}</code>",
                esc(&row.try_get::<String, _>("id").unwrap_or_default())
            ),
            esc(&row.try_get::<String, _>("plan_code").unwrap_or_default()),
            esc(&row.try_get::<String, _>("status").unwrap_or_default()),
            format!(
                "<code>{}</code>",
                esc(&row.try_get::<String, _>("provider_subscription_id").unwrap_or_default())
            ),
            format!(
                "<code>{}</code>",
                esc(&row
                    .try_get::<Option<String>, _>("provider_customer_id")
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "—".to_owned()))
            ),
        ])
        .collect();
    let reconcile_block = if state.config.billing_provider == "stripe" || !linked.is_empty() {
        let rows = if reconcile_rows.is_empty() {
            vec![vec![
                "—".to_owned(),
                "—".to_owned(),
                "—".to_owned(),
                "（无已链接订阅）".to_owned(),
                "—".to_owned(),
            ]]
        } else {
            reconcile_rows
        };
        format!(
            r#"
  <div class="card" style="margin-top:16px;">
    <div class="card-header"><h2>Stripe 对账（subscription ↔ BA）</h2></div>
    <div class="card-body" style="padding:0;">
      {table}
    </div>
  </div>"#,
            table = crate::ui::table(
                &[
                    "billing_account_id".to_owned(),
                    "plan".to_owned(),
                    "status".to_owned(),
                    "provider_subscription_id".to_owned(),
                    "provider_customer_id".to_owned(),
                ],
                &rows,
                "—",
            )
        )
    } else {
        String::new()
    };
    let note = "付费以 billing_accounts（个人组织 BA）+ principals.plan_code 投影为准；MA3_PAID_PRINCIPAL_IDS 仍可作为 env 白名单覆盖。完整 Stripe billing 尚未接入。";
    let body = format!(
        r#"
  {nav}
  {flash}
  <div class="alert info">{note}</div>
  {cards}
  <div class="card" style="margin-top:16px;">
    <div class="card-header"><h2>环境变量白名单（只读）</h2></div>
    <div class="card-body" style="padding:0;">{env_table}</div>
  </div>
  {reconcile_block}
  <p class="card-muted" style="margin-top:12px;">
    要持久化付费身份，请到 <a href="{base}/ui/observatory/users/">用户 / 付费</a>
    将用户设为 Pro（写入个人组织的 <code>billing_accounts</code>，并投影到 <code>principals.plan_code</code>）。
  </p>"#,
        nav = obs_nav(&base, "billing"),
        flash = obs_flash(&params),
        note = esc(note),
        cards = cards,
        env_table = crate::ui::table(&["Principal ID".to_owned(), "来源".to_owned()], &env_rows, "—"),
        reconcile_block = reconcile_block,
        base = esc(&base),
    );
    observatory_page(&state, &headers, &params, "付费概况", "运营查看：付费用户、组织与 billing accounts（无 Stripe）。", body).await
}

pub async fn ui_observatory_users(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let _actor = observatory_admin(&state, &headers).await?;
    let base = ui_base(&state, &headers);
    let q = params.get("q").cloned().unwrap_or_default();
    let paid_only = matches!(
        params.get("paid_only").map(String::as_str),
        Some("1") | Some("true") | Some("on") | Some("yes")
    );
    let like = format!("%{}%", q.trim().to_lowercase());
    let rows = sqlx::query(&state.db.sql(
        "SELECT id AS principal_id,display_name,plan_code,created_at FROM principals
         WHERE kind='user' AND (lower(display_name) LIKE ? OR id LIKE ?)
         ORDER BY created_at DESC LIMIT 100",
    ))
    .bind(&like)
    .bind(format!("%{}%", q.trim()))
    .fetch_all(&state.db.pool)
    .await?;
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut total = 0i64;
    for row in rows {
        let pid: String = row.try_get("principal_id").unwrap_or_default();
        let plan: String = row
            .try_get::<String, _>("plan_code")
            .unwrap_or_else(|_| "free".to_owned());
        let env_hit = state.config.paid_principal_ids.iter().any(|id| id == &pid);
        let effective = plan == "pro" || env_hit;
        if paid_only && !effective {
            continue;
        }
        total += 1;
        let mut sources = Vec::new();
        if plan == "pro" {
            sources.push("db");
        }
        if env_hit {
            sources.push("env");
        }
        let paid_badge = if effective {
            crate::ui::badge("付费", "success")
        } else {
            crate::ui::badge("免费", "muted")
        };
        let action = if effective {
            format!(
                r#"<form method="post" action="{base}/ui/observatory/users/plan" style="display:inline;" onsubmit="return confirm('确认取消付费（设为 free）？环境白名单仍会覆盖。');"><input type="hidden" name="principal_id" value="{pid}" /><input type="hidden" name="plan_code" value="free" /><input type="hidden" name="q" value="{q}" /><input type="hidden" name="paid_only" value="{paid_only}" /><button type="submit" class="btn">取消付费</button></form>"#,
                base = esc(&base),
                pid = esc(&pid),
                q = esc(&q),
                paid_only = if paid_only { 1 } else { 0 },
            )
        } else {
            format!(
                r#"<form method="post" action="{base}/ui/observatory/users/plan" style="display:inline;" onsubmit="return confirm('确认设为付费用户（Pro）？');"><input type="hidden" name="principal_id" value="{pid}" /><input type="hidden" name="plan_code" value="pro" /><input type="hidden" name="q" value="{q}" /><input type="hidden" name="paid_only" value="{paid_only}" /><button type="submit" class="btn primary">设为付费</button></form>"#,
                base = esc(&base),
                pid = esc(&pid),
                q = esc(&q),
                paid_only = if paid_only { 1 } else { 0 },
            )
        };
        table_rows.push(vec![
            format!("<code>{}</code>", esc(&pid)),
            esc(row.try_get::<String, _>("display_name").ok().as_deref().unwrap_or("")),
            paid_badge,
            esc(&plan),
            esc(&sources.join(",")),
            esc(row.try_get::<String, _>("created_at").ok().as_deref().unwrap_or("")),
            action,
        ]);
    }
    let checked = if paid_only { " checked" } else { "" };
    let body = format!(
        r#"
  {nav}
  {flash}
  <div class="card">
    <div class="card-header"><h2>用户付费状态（{total}）</h2></div>
    <div class="card-body">
      <form method="get" action="{base}/ui/observatory/users/" class="actions" style="margin-bottom:12px;">
        <input type="search" name="q" value="{q}" placeholder="显示名或 principal_id" style="min-width:240px;" />
        <label style="margin-left:8px;"><input type="checkbox" name="paid_only" value="1"{checked} /> 仅付费</label>
        <button type="submit" class="btn">搜索</button>
      </form>
      <div class="alert info">将用户设为付费会更新个人组织的 <code>billing_accounts.plan_code</code>（并投影到 <code>principals.plan_code</code>）。无需改 env / 重启。管理 API：<code>PATCH /api/admin/billing-accounts/&lt;ba_id&gt;</code>。</div>
      {table}
    </div>
  </div>"#,
        nav = obs_nav(&base, "users"),
        flash = obs_flash(&params),
        total = total,
        base = esc(&base),
        q = esc(&q),
        checked = checked,
        table = crate::ui::table(
            &[
                "Principal ID".to_owned(),
                "显示名".to_owned(),
                "生效".to_owned(),
                "DB plan".to_owned(),
                "来源".to_owned(),
                "创建时间".to_owned(),
                "操作".to_owned(),
            ],
            &table_rows,
            "—",
        ),
    );
    observatory_page(&state, &headers, &params, "用户 / 付费", "查看与设置付费用户（Pro）。", body).await
}

#[derive(Deserialize)]
pub struct ObservatoryPlanForm {
    principal_id: String,
    plan_code: String,
    #[serde(default)]
    q: String,
    #[serde(default)]
    paid_only: String,
}

pub async fn ui_observatory_set_plan(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Form(form): axum::extract::Form<ObservatoryPlanForm>,
) -> Result<Response, ApiError> {
    let actor = observatory_admin(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    let base = ui_base(&state, &headers);
    let redirect_q = format!(
        "q={}&paid_only={}",
        encode_query(&form.q),
        encode_query(&form.paid_only)
    );
    let code = form.plan_code.trim().to_ascii_lowercase();
    if !matches!(code.as_str(), "free" | "pro") {
        return Ok(crate::server::redirect_status(
            &format!(
                "{base}/ui/observatory/users/?{redirect_q}&error={}",
                encode_query("plan_code 仅支持 free/pro")
            ),
            StatusCode::SEE_OTHER,
        ));
    }
    let paid = code == "pro";
    let principal_id = form.principal_id.trim().to_owned();
    let result = api_patch_user_plan(
        State(state.clone()),
        headers,
        Path(principal_id.clone()),
        Json(PatchUserPlanBody { paid }),
    )
    .await;
    match result {
        Ok(_) => {
            let label = if paid {
                "已设为付费 (pro)"
            } else {
                "已取消付费 (free)"
            };
            Ok(crate::server::redirect_status(
                &format!(
                    "{base}/ui/observatory/users/?{redirect_q}&ok={}",
                    encode_query(&format!("{label}: {principal_id}"))
                ),
                StatusCode::SEE_OTHER,
            ))
        }
        Err(error) => Ok(crate::server::redirect_status(
            &format!(
                "{base}/ui/observatory/users/?{redirect_q}&error={}",
                encode_query(&error_message(&error))
            ),
            StatusCode::SEE_OTHER,
        )),
    }
}

pub async fn ui_observatory_orgs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let _actor = observatory_admin(&state, &headers).await?;
    let base = ui_base(&state, &headers);
    let rows = sqlx::query(&state.db.sql(
        "SELECT o.id,o.name,o.kind,o.owner_principal_id,o.billing_account_id,
                COALESCE(m.member_count,0) AS member_count
         FROM organizations o
         LEFT JOIN (
           SELECT org_id,COUNT(*) AS member_count FROM org_members
           WHERE seat_status='active' GROUP BY org_id
         ) m ON m.org_id=o.id
         ORDER BY o.kind,o.name LIMIT 300",
    ))
    .fetch_all(&state.db.pool)
    .await?;
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    for row in &rows {
        let owner = row
            .try_get::<Option<String>, _>("owner_principal_id")
            .ok()
            .flatten()
            .unwrap_or_default();
        let owner_plan: Option<String> = if owner.is_empty() {
            None
        } else {
            sqlx::query_scalar(&state.db.sql("SELECT plan_code FROM principals WHERE id=?"))
                .bind(&owner)
                .fetch_optional(&state.db.pool)
                .await
                .ok()
                .flatten()
        };
        let owner_paid = state.config.paid_principal_ids.iter().any(|id| id == &owner)
            || owner_plan.as_deref() == Some("pro");
        let billing = row
            .try_get::<Option<String>, _>("billing_account_id")
            .ok()
            .flatten()
            .unwrap_or_default();
        let billing_label = if billing.starts_with("ba_") {
            let plan: Option<String> = sqlx::query_scalar(&state.db.sql(
                "SELECT plan_code FROM billing_accounts WHERE id=?",
            ))
            .bind(&billing)
            .fetch_optional(&state.db.pool)
            .await
            .ok()
            .flatten();
            match plan {
                Some(plan) => format!("{billing} ({plan})"),
                None => billing.clone(),
            }
        } else if billing.is_empty() {
            "—".to_owned()
        } else {
            billing.clone()
        };
        let owner_badge = if owner_paid {
            crate::ui::badge("owner付费", "success")
        } else {
            crate::ui::badge("owner免费", "muted")
        };
        table_rows.push(vec![
            format!(
                "<code>{}</code>",
                esc(&row.try_get::<String, _>("id").unwrap_or_default())
            ),
            esc(&row.try_get::<String, _>("name").unwrap_or_default()),
            crate::ui::badge(&row.try_get::<String, _>("kind").unwrap_or_default(), "muted"),
            format!("<code>{}</code>", esc(if owner.is_empty() { "—" } else { &owner })),
            owner_badge,
            esc(&billing_label),
            esc(&row.try_get::<i64, _>("member_count").unwrap_or(0).to_string()),
        ]);
    }
    let body = format!(
        r#"
  {nav}
  {flash}
  <div class="card">
    <div class="card-header"><h2>组织与付费标签（{count}）</h2></div>
    <div class="card-body">
      <div class="alert info">组织 <code>billing_account_id</code> 现为真实 <code>ba_*</code> 账户（P0）。列表中显示 BA id 与 <code>plan_code</code>（如 <code>team_stub</code> / <code>team</code> / <code>pro</code>）。</div>
      {table}
    </div>
  </div>"#,
        nav = obs_nav(&base, "orgs"),
        flash = obs_flash(&params),
        count = rows.len(),
        table = crate::ui::table(
            &[
                "Org ID".to_owned(),
                "名称".to_owned(),
                "类型".to_owned(),
                "Owner".to_owned(),
                "Owner 状态".to_owned(),
                "billing_account_id".to_owned(),
                "成员数".to_owned(),
            ],
            &table_rows,
            "—",
        ),
    );
    observatory_page(&state, &headers, &params, "组织", "组织列表与 billing 标签。", body).await
}

pub async fn ui_observatory_local_users(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let _actor = observatory_admin(&state, &headers).await?;
    let locale = crate::ui::resolve_locale(&headers, &params);
    let base = ui_base(&state, &headers);
    let body = if !state.config.local_auth_enabled() {
        format!(
            r#"
  {nav}
  <div class="alert info">当前未启用本地账号（OIDC 已配置，或 <code>MA3_LOCAL_AUTH=0</code>）。</div>"#,
            nav = obs_nav(&base, "local"),
        )
    } else {
        let accounts = repo::list_local_accounts(&state.db, 500).await?;
        let mut rows: Vec<Vec<String>> = Vec::new();
        for acc in &accounts {
            let username = acc["username"].as_str().unwrap_or_default();
            let is_admin = acc["is_admin"].as_bool().unwrap_or(false);
            let admin_badge = if is_admin {
                crate::ui::badge("管理员", "success")
            } else {
                crate::ui::badge("普通", "muted")
            };
            let toggle = if is_admin { "0" } else { "1" };
            let label = if is_admin { "取消管理员" } else { "设为管理员" };
            let action = format!(
                r#"
            <form method="post" action="{base}/ui/observatory/local-users/admin" style="display:inline;" onsubmit="return confirm('确认修改管理员权限？');">
              <input type="hidden" name="username" value="{username}" />
              <input type="hidden" name="is_admin" value="{toggle}" />
              <button type="submit" class="btn">{label}</button>
            </form>"#,
                base = esc(&base),
                username = esc(username),
                toggle = toggle,
                label = esc(label),
            );
            rows.push(vec![
                esc(username),
                format!(
                    "<code>{}</code>",
                    esc(acc["principal_id"].as_str().unwrap_or_default())
                ),
                admin_badge,
                esc(acc["created_at"].as_str().unwrap_or_default()),
                action,
            ]);
        }
        let reg_open = repo::is_registration_open(&state.db, &state.config).await?;
        let toggle_val = if reg_open { "0" } else { "1" };
        let toggle_label = if reg_open {
            "关闭开放注册"
        } else {
            "开启开放注册"
        };
        format!(
            r#"
  {nav}
  {flash}
  <div class="card">
    <div class="card-header"><h2>本地账号（{count}）</h2></div>
    <div class="card-body">
      <div class="alert info">
        开放注册：{state_label}（数据库覆盖 env；无需重启）。
        首个注册用户自动成为管理员。也可访问 <a href="{base}/auth/register">/auth/register</a>
        或 <a href="{base}/ui/setup/">/ui/setup/</a>。
      </div>
      <form method="post" action="{base}/ui/observatory/local-users/registration" style="margin-bottom:16px;" onsubmit="return confirm('确认修改开放注册？');">
        <input type="hidden" name="open" value="{toggle_val}" />
        <button type="submit" class="btn">{toggle_label}</button>
      </form>
      {table}
    </div>
  </div>"#,
            nav = obs_nav(&base, "local"),
            flash = obs_flash(&params),
            count = accounts.len(),
            state_label = if reg_open { "开" } else { "关" },
            base = esc(&base),
            toggle_val = toggle_val,
            toggle_label = esc(toggle_label),
            table = crate::ui::table(
                &[
                    "用户名".to_owned(),
                    "Principal".to_owned(),
                    "角色".to_owned(),
                    "创建时间".to_owned(),
                    "操作".to_owned(),
                ],
                &rows,
                "—",
            ),
        )
    };
    let _ = locale;
    observatory_page(
        &state,
        &headers,
        &params,
        "本地账号",
        "自托管本地用户注册与管理员管理。",
        body,
    )
    .await
}

#[derive(Deserialize)]
pub struct ObservatoryLocalAdminForm {
    username: String,
    is_admin: String,
}

pub async fn ui_observatory_local_admin(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Form(form): axum::extract::Form<ObservatoryLocalAdminForm>,
) -> Result<Response, ApiError> {
    let actor = observatory_admin(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    let base = ui_base(&state, &headers);
    if !state.config.local_auth_enabled() {
        return Ok(crate::server::redirect_status(
            &format!(
                "{base}/ui/observatory/local-users/?error={}",
                encode_query("local auth off")
            ),
            StatusCode::SEE_OTHER,
        ));
    }
    let want_admin = matches!(form.is_admin.trim(), "1" | "true" | "yes" | "on");
    match api_patch_local_user(
        State(state),
        headers,
        Path(form.username.clone()),
        Json(PatchLocalUserBody {
            is_admin: want_admin,
        }),
    )
    .await
    {
        Ok(_) => Ok(crate::server::redirect_status(
            &format!(
                "{base}/ui/observatory/local-users/?ok={}",
                encode_query(&format!("updated: {}", form.username))
            ),
            StatusCode::SEE_OTHER,
        )),
        Err(error) => Ok(crate::server::redirect_status(
            &format!(
                "{base}/ui/observatory/local-users/?error={}",
                encode_query(&error_message(&error))
            ),
            StatusCode::SEE_OTHER,
        )),
    }
}

pub async fn ui_observatory_local_registration(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Form(form): axum::extract::Form<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let actor = observatory_admin(&state, &headers).await?;
    assert_mutating_auth(&state, &headers, &actor)?;
    let base = ui_base(&state, &headers);
    if !state.config.local_auth_enabled() {
        return Ok(crate::server::redirect_status(
            &format!(
                "{base}/ui/observatory/local-users/?error={}",
                encode_query("local auth off")
            ),
            StatusCode::SEE_OTHER,
        ));
    }
    let open = match form.get("open").map(String::as_str) {
        Some(value) => matches!(value, "1" | "true" | "yes" | "on"),
        None => !repo::is_registration_open(&state.db, &state.config).await?,
    };
    crate::schema::set_setting(
        &state.db,
        "local_registration_open",
        if open { "true" } else { "false" },
    )
    .await?;
    let msg = if open {
        "registration opened"
    } else {
        "registration closed"
    };
    Ok(crate::server::redirect_status(
        &format!(
            "{base}/ui/observatory/local-users/?ok={}",
            encode_query(msg)
        ),
        StatusCode::SEE_OTHER,
    ))
}

pub async fn ui_observatory_feedback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(record_id): Path<String>,
    axum::extract::Form(form): axum::extract::Form<FeedbackForm>,
) -> Result<Response, ApiError> {
    let _actor = observatory_admin(&state, &headers).await?;
    Ok(crate::server::redirect_status(
        &format!("/ui/records/{record_id}/feedback?vote={}", encode_query(&form.vote)),
        StatusCode::TEMPORARY_REDIRECT,
    ))
}

pub async fn registration_invite_preview(state: &AppState, token: &str) -> Result<Value, ApiError> {
    let row = invite_by_token(state, token)
        .await?
        .ok_or_else(|| ApiError::not_found("invite not found"))?;
    let org = org_row(state, row["org_id"].as_str().unwrap_or_default()).await?;
    let payload = public_invite(
        &row,
        org.as_ref().and_then(|o| o["name"].as_str()).map(str::to_owned),
    );
    if payload["status"] != "active" {
        return Err(ApiError::new(
            StatusCode::GONE,
            format!("invite is {}", payload["status"].as_str().unwrap_or("inactive")),
        ));
    }
    Ok(payload)
}

pub async fn registration_invite_redeem(
    state: &AppState,
    token: &str,
    principal_id: &str,
) -> Result<Value, ApiError> {
    let row = invite_by_token(state, token)
        .await?
        .ok_or_else(|| ApiError::not_found("invite not found"))?;
    let payload = public_invite(
        &row,
        org_row(state, row["org_id"].as_str().unwrap_or_default())
            .await?
            .and_then(|o| o["name"].as_str().map(str::to_owned)),
    );
    if payload["status"] != "active" {
        return Err(ApiError::new(
            StatusCode::GONE,
            format!("invite is {}", payload["status"].as_str().unwrap_or("inactive")),
        ));
    }
    let org_id = row["org_id"].as_str().unwrap_or_default().to_owned();
    let role = row["role"].as_str().unwrap_or("member").to_owned();
    let alias = row["member_alias"].as_str().map(str::to_owned);
    crate::billing::admit_org_member(
        state,
        &org_id,
        principal_id,
        &role,
        alias.as_deref(),
        row["id"].as_str(),
    )
    .await?;
    Ok(json!({
        "org_id": org_id,
        "org_name": payload["org_name"],
        "role": role,
        "alias": alias,
        "consumed": true,
    }))
}

// ------------------------------------------------------ billing maintenance

pub async fn billing_maintenance(state: &AppState) -> Result<(), ApiError> {
    // Durable usage counters are incremented at read admission; maintenance
    // only runs the past-due grace clock/revocation job.
    crate::billing::billing_maintenance(state).await
}
