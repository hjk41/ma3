//! Durable read-unit metering, quota admission, billing summaries and the
//! past-due grace lifecycle.
//!
//! Semantics are ported from the legacy Python services:
//! `usage_service`, `billing_service`, `billing_grace_service` and
//! `billing_jobs`. The durable `usage_monthly` counter is the source of truth;
//! `usage_events` is an append-only audit trail and is never re-summed into
//! the counter.
use crate::auth::{self, Actor};
use crate::config::Config;
use crate::database::Database;
use crate::repo;
use crate::server::{ApiError, AppState};
use axum::http::StatusCode;
use chrono::{DateTime, Datelike, TimeZone, Utc};
use serde_json::{json, Value};
use sqlx::Row;

pub const BILLABLE_READ_TOOLS: &[&str] = &["ma3_context", "ma3_case"];
pub const GRACE_DAYS: i64 = 30;

const QUOTA_KEYS: &[&str] = &[
    "read_units_per_month",
    "storage_bytes_total",
    "storage_bytes_per_library",
    "max_keys",
    "max_libraries",
    "included_seats",
    "rpm",
    "requests_per_minute",
];

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

fn parse_utc(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|value| value.with_timezone(&Utc))
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S")
                .ok()
                .map(|naive| Utc.from_utc_datetime(&naive))
        })
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S")
                .ok()
                .map(|naive| Utc.from_utc_datetime(&naive))
        })
}

/// Python's ISO UTC month key: first day of the current month at 00:00:00+00:00.
pub fn period(now: DateTime<Utc>) -> (String, String) {
    let start = Utc
        .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
        .single()
        .unwrap_or(now);
    let end = if start.month() == 12 {
        Utc.with_ymd_and_hms(start.year() + 1, 1, 1, 0, 0, 0).single()
    } else {
        Utc.with_ymd_and_hms(start.year(), start.month() + 1, 1, 0, 0, 0).single()
    }
    .unwrap_or(start);
    (
        start.to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
        end.to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
    )
}

pub fn read_units(records_returned: i64) -> i64 {
    let records = records_returned.max(0);
    ((records + 9) / 10).max(1)
}

fn payload_length_expr(db: &Database, alias: &str) -> String {
    if db.backend == crate::database::Backend::Postgres {
        format!("octet_length(COALESCE({alias}.payload_json::text,''))")
    } else {
        format!("LENGTH(CAST(COALESCE({alias}.payload_json,'') AS BLOB))")
    }
}

fn column_bytes_expr(db: &Database, alias: &str, column: &str) -> String {
    if db.backend == crate::database::Backend::Postgres {
        format!("octet_length({alias}.{column})")
    } else {
        format!("LENGTH(CAST({alias}.{column} AS BLOB))")
    }
}

async fn account_row(db: &Database, ba_id: &str) -> Result<Option<Value>, ApiError> {
    let row = sqlx::query(&db.sql(
        "SELECT id,owner_type,owner_id,plan_code,status,current_period_start,
                current_period_end,provider,provider_customer_id,
                provider_subscription_id,created_at
         FROM billing_accounts WHERE id=?",
    ))
    .bind(ba_id)
    .fetch_optional(&db.pool)
    .await?;
    Ok(row.map(|row| {
        json!({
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
        })
    }))
}

pub async fn effective_quota(
    db: &Database,
    config: &Config,
    ba_id: &str,
    quota_key: &str,
) -> Result<i64, ApiError> {
    if !QUOTA_KEYS.contains(&quota_key) {
        return Err(ApiError::bad_request(json!({"error":"unknown_quota"})));
    }
    let account = account_row(db, ba_id)
        .await?
        .ok_or_else(|| ApiError::not_found(json!({"error":"billing_account_not_found"})))?;
    let owner_type = account["owner_type"].as_str().unwrap_or_default();
    let owner_id = account["owner_id"].as_str().unwrap_or_default();

    // Break-glass Pro allowlist for personal organizations.
    if owner_type == "org" {
        let org = sqlx::query(&db.sql(
            "SELECT kind,owner_principal_id FROM organizations WHERE id=?",
        ))
        .bind(owner_id)
        .fetch_optional(&db.pool)
        .await?;
        if let Some(org) = org {
            let kind: String = org.try_get("kind").unwrap_or_default();
            let owner_principal: Option<String> =
                org.try_get::<Option<String>, _>("owner_principal_id").ok().flatten();
            if kind == "personal"
                && owner_principal
                    .as_deref()
                    .is_some_and(|owner| config.paid_principal_ids.iter().any(|paid| paid == owner))
            {
                let value: Option<i64> = sqlx::query_scalar(&db.sql(&format!(
                    "SELECT {quota_key} FROM plans WHERE code='pro'"
                )))
                .fetch_optional(&db.pool)
                .await?;
                if let Some(value) = value {
                    return Ok(value);
                }
            }
        }
    }

    let stamp = now_iso();
    let override_value: Option<i64> = sqlx::query_scalar(&db.sql(
        "SELECT value FROM quota_overrides
         WHERE billing_account_id=? AND quota_key=?
           AND (expires_at IS NULL OR expires_at>?)",
    ))
    .bind(ba_id)
    .bind(quota_key)
    .bind(&stamp)
    .fetch_optional(&db.pool)
    .await?;
    if let Some(value) = override_value {
        return Ok(value);
    }

    let plan_code = account["plan_code"].as_str().unwrap_or("free");
    let value: Option<i64> = sqlx::query_scalar(&db.sql(&format!(
        "SELECT {quota_key} FROM plans WHERE code=?"
    )))
    .bind(plan_code)
    .fetch_optional(&db.pool)
    .await?;
    value.ok_or_else(|| ApiError::bad_request(json!({"error":"unknown_plan"})))
}

pub async fn monthly_read_units(db: &Database, ba_id: &str) -> Result<i64, ApiError> {
    let (start, _) = period(Utc::now());
    let used: Option<i64> = sqlx::query_scalar(&db.sql(
        "SELECT CAST(COALESCE(SUM(read_units),0) AS BIGINT) FROM usage_monthly
         WHERE billing_account_id=? AND period_start=?",
    ))
    .bind(ba_id)
    .bind(&start)
    .fetch_one(&db.pool)
    .await?;
    Ok(used.unwrap_or(0))
}

pub async fn read_quota_state(
    db: &Database,
    config: &Config,
    ba_id: &str,
) -> Result<Value, ApiError> {
    let (period_start, period_end) = period(Utc::now());
    let used = monthly_read_units(db, ba_id).await?;
    let limit = effective_quota(db, config, ba_id, "read_units_per_month").await?;
    let warn = limit > 0 && (used as f64) >= (limit as f64) * 0.8;
    Ok(json!({
        "used": used,
        "limit": limit,
        "remaining": (limit - used).max(0),
        "warn": warn,
        "exceeded": used >= limit,
        "period_start": period_start,
        "period_end": period_end,
    }))
}

pub async fn resolve_billing_account(state: &AppState, actor: &Actor) -> Option<String> {
    if let Some(ba) = &actor.billing_account_id {
        return Some(ba.clone());
    }
    if !actor.is_authenticated() {
        return None;
    }
    auth::billing_account_for_principal(&state.db, &actor.principal_id)
        .await
        .ok()
        .flatten()
}

pub async fn assert_read_allowed(state: &AppState, ba_id: &str) -> Result<(), ApiError> {
    if !state.config.read_quota_enforce {
        return Ok(());
    }
    let quota = read_quota_state(&state.db, &state.config, ba_id).await?;
    if quota["exceeded"].as_bool().unwrap_or(false) {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            json!({
                "error": "read_quota_exceeded",
                "message": "monthly read quota exceeded"
            }),
        ));
    }
    Ok(())
}

/// Synchronously increment the durable monthly counter and persist the audit row.
pub async fn record_read_usage(
    db: &Database,
    ba_id: &str,
    tool_name: &str,
    records_returned: i64,
    status_code: i64,
) -> Result<i64, ApiError> {
    if !BILLABLE_READ_TOOLS.contains(&tool_name) || !(200..300).contains(&status_code) {
        return Ok(0);
    }
    let units = read_units(records_returned);
    let (period_start, _) = period(Utc::now());
    sqlx::query(&db.sql(
        "INSERT INTO usage_monthly(billing_account_id,period_start,read_units)
         VALUES (?,?,?)
         ON CONFLICT(billing_account_id,period_start) DO UPDATE SET
           read_units=usage_monthly.read_units + excluded.read_units",
    ))
    .bind(ba_id)
    .bind(&period_start)
    .bind(units)
    .execute(&db.pool)
    .await?;
    sqlx::query(&db.sql(
        "INSERT INTO usage_events(id,billing_account_id,tool_name,units,records_returned,status_code,created_at)
         VALUES (?,?,?,?,?,?,?)",
    ))
    .bind(repo::new_id("ue"))
    .bind(ba_id)
    .bind(tool_name)
    .bind(units)
    .bind(records_returned)
    .bind(status_code)
    .bind(now_iso())
    .execute(&db.pool)
    .await?;
    Ok(units)
}

pub async fn quota_block(state: &AppState, ba_id: &str) -> Value {
    match read_quota_state(&state.db, &state.config, ba_id).await {
        Ok(state) => {
            let warn = state["warn"].as_bool().unwrap_or(false);
            json!({
                "read_units": {
                    "used": state["used"],
                    "limit": state["limit"],
                    "remaining": state["remaining"],
                },
                "warnings": if warn { json!(["Monthly read quota is near or above its limit."]) } else { json!([]) },
            })
        }
        Err(_) => json!({"read_units": {"used": 0, "limit": 0, "remaining": 0}, "warnings": []}),
    }
}

pub async fn seat_usage(db: &Database, org_id: &str) -> Result<Value, ApiError> {
    let org = sqlx::query(&db.sql("SELECT billing_account_id FROM organizations WHERE id=?"))
        .bind(org_id)
        .fetch_optional(&db.pool)
        .await?;
    let ba_id = org
        .and_then(|row| row.try_get::<Option<String>, _>("billing_account_id").ok().flatten())
        .unwrap_or_default();
    let included_seats: Option<i64> = sqlx::query_scalar(&db.sql(
        "SELECT p.included_seats FROM billing_accounts b JOIN plans p ON p.code=b.plan_code WHERE b.id=?",
    ))
    .bind(&ba_id)
    .fetch_optional(&db.pool)
    .await?;
    let active: i64 = sqlx::query_scalar(&db.sql(
        "SELECT COUNT(*) FROM org_members WHERE org_id=? AND seat_status='active'",
    ))
    .bind(org_id)
    .fetch_one(&db.pool)
    .await
    .unwrap_or(0);
    let pending: Option<i64> = sqlx::query_scalar(&db.sql(
        "SELECT CAST(COALESCE(SUM(max_uses - uses_count),0) AS BIGINT) FROM org_invites
         WHERE org_id=? AND revoked_at IS NULL AND uses_count<max_uses
           AND (expires_at IS NULL OR expires_at>?)",
    ))
    .bind(org_id)
    .bind(now_iso())
    .fetch_one(&db.pool)
    .await?;
    let pending = pending.unwrap_or(0);
    Ok(json!({
        "active_members": active,
        "pending_invite_uses": pending,
        "used": active + pending,
        "included_seats": included_seats.unwrap_or(1),
    }))
}

pub async fn sum_org_storage_bytes(db: &Database, org_id: &str) -> Result<i64, ApiError> {
    let payload_length = payload_length_expr(db, "r");
    let problem_length = column_bytes_expr(db, "r", "problem");
    let outcome_length = column_bytes_expr(db, "r", "outcome");
    let result_length = column_bytes_expr(db, "r", "result_summary");
    let total: Option<i64> = sqlx::query_scalar(&db.sql(&format!(
        "SELECT CAST(COALESCE(SUM({problem_length}+{outcome_length}+{result_length}+{payload_length}),0) AS BIGINT)
         FROM records r JOIN libraries l ON l.id=r.library_id
         WHERE l.org_id=? AND l.id<>? AND r.status IN ('active','buffered','draft')"
    )))
    .bind(org_id)
    .bind(crate::schema::DEFAULT_LIBRARY_ID)
    .fetch_one(&db.pool)
    .await?;
    Ok(total.unwrap_or(0))
}

pub async fn refresh_library_counters(db: &Database, library_id: &str) -> Result<(), ApiError> {
    let payload_length = payload_length_expr(db, "records");
    let problem_length = column_bytes_expr(db, "records", "problem");
    let outcome_length = column_bytes_expr(db, "records", "outcome");
    let result_length = column_bytes_expr(db, "records", "result_summary");
    sqlx::query(&db.sql(&format!(
        "UPDATE libraries SET
           active_record_count = (
             SELECT COUNT(*) FROM records
             WHERE records.library_id=libraries.id
               AND records.status IN ('active','buffered','draft')
           ),
           storage_bytes = (
             SELECT CAST(COALESCE(SUM(
               {problem_length}+{outcome_length}
               +{result_length}+{payload_length}),0) AS BIGINT)
             FROM records
             WHERE records.library_id=libraries.id
               AND records.status IN ('active','buffered','draft')
           )
         WHERE id=?"
    )))
    .bind(library_id)
    .execute(&db.pool)
    .await?;
    Ok(())
}

async fn library_billing_account(
    db: &Database,
    library_id: &str,
) -> Result<Option<(String, String)>, ApiError> {
    let row = sqlx::query(&db.sql(
        "SELECT l.org_id,o.billing_account_id
         FROM libraries l LEFT JOIN organizations o ON o.id=l.org_id
         WHERE l.id=?",
    ))
    .bind(library_id)
    .fetch_optional(&db.pool)
    .await?;
    Ok(row.and_then(|row| {
        let org_id: Option<String> = row.try_get("org_id").ok();
        let ba_id: Option<String> =
            row.try_get::<Option<String>, _>("billing_account_id").ok().flatten();
        match (org_id, ba_id) {
            (Some(org_id), Some(ba_id)) if ba_id.starts_with("ba_") => Some((org_id, ba_id)),
            _ => None,
        }
    }))
}

pub async fn org_is_past_due(state: &AppState, org_id: &str) -> Result<bool, ApiError> {
    let row = sqlx::query(&state.db.sql(
        "SELECT b.status FROM organizations o
         JOIN billing_accounts b ON b.id=o.billing_account_id
         WHERE o.id=?",
    ))
    .bind(org_id)
    .fetch_optional(&state.db.pool)
    .await?;
    Ok(row
        .and_then(|row| row.try_get::<String, _>("status").ok())
        .as_deref()
        == Some("past_due"))
}

pub async fn assert_library_not_past_due(
    state: &AppState,
    library_id: &str,
) -> Result<(), ApiError> {
    let Some((_, ba_id)) = library_billing_account(&state.db, library_id).await? else {
        return Ok(());
    };
    let status: Option<String> =
        sqlx::query_scalar(&state.db.sql("SELECT status FROM billing_accounts WHERE id=?"))
            .bind(&ba_id)
            .fetch_optional(&state.db.pool)
            .await?;
    if status.as_deref() == Some("past_due") {
        return Err(ApiError::forbidden(json!({"error":"billing_past_due"})));
    }
    Ok(())
}

/// Apply team pooled-storage admission to a write. Returns true when the
/// projected usage crosses the 80% soft warning line.
pub async fn org_storage_guard(
    state: &AppState,
    library_id: &str,
    problem: &str,
    outcome: &str,
    result_summary: &str,
    payload: &Value,
) -> Result<bool, ApiError> {
    if library_id == crate::schema::DEFAULT_LIBRARY_ID {
        return Ok(false);
    }
    let Some((org_id, ba_id)) = library_billing_account(&state.db, library_id).await? else {
        return Ok(false);
    };
    let kind: Option<String> =
        sqlx::query_scalar(&state.db.sql("SELECT kind FROM organizations WHERE id=?"))
            .bind(&org_id)
            .fetch_optional(&state.db.pool)
            .await?;
    if kind.as_deref() != Some("team") {
        return Ok(false);
    }
    let used = sum_org_storage_bytes(&state.db, &org_id).await?;
    let size = (problem.len()
        + outcome.len()
        + result_summary.len()
        + serde_json::to_string(payload).unwrap_or_default().len()) as i64;
    let projected = used + size;
    let limit = effective_quota(&state.db, &state.config, &ba_id, "storage_bytes_total").await?;
    let warn = (projected as f64) >= (limit as f64) * 0.8;
    if projected > limit && state.config.org_storage_quota_enforce {
        return Err(ApiError::forbidden(
            json!({"error":"org_storage_quota_exceeded"}),
        ));
    }
    Ok(warn)
}

pub async fn billing_summary(state: &AppState, ba_id: &str) -> Result<Value, ApiError> {
    let account = account_row(&state.db, ba_id)
        .await?
        .ok_or_else(|| ApiError::not_found("billing account not found"))?;
    let owner_type = account["owner_type"].as_str().unwrap_or_default();
    let owner_id = account["owner_id"].as_str().unwrap_or_default();
    let org = if owner_type == "org" {
        let row = sqlx::query(&state.db.sql(
            "SELECT id,kind,owner_principal_id FROM organizations WHERE id=?",
        ))
        .bind(owner_id)
        .fetch_optional(&state.db.pool)
        .await?;
        row.map(|row| {
            json!({
                "id": row.try_get::<String,_>("id").unwrap_or_default(),
                "kind": row.try_get::<String,_>("kind").unwrap_or_default(),
                "owner_principal_id": row.try_get::<Option<String>,_>("owner_principal_id").ok().flatten(),
            })
        })
    } else {
        None
    };

    let mut plan_code = account["plan_code"].as_str().unwrap_or("free").to_owned();
    if let Some(org) = &org {
        if org["kind"] == "personal" {
            if let Some(owner) = org["owner_principal_id"].as_str() {
                if state.config.paid_principal_ids.iter().any(|paid| paid == owner) {
                    plan_code = "pro".to_owned();
                }
            }
        }
    }

    let reads = read_quota_state(&state.db, &state.config, ba_id).await?;
    let storage_limit =
        effective_quota(&state.db, &state.config, ba_id, "storage_bytes_total").await?;
    let key_limit = effective_quota(&state.db, &state.config, ba_id, "max_keys").await?;
    let library_limit =
        effective_quota(&state.db, &state.config, ba_id, "max_libraries").await?;
    let rpm = effective_quota(&state.db, &state.config, ba_id, "rpm")
        .await
        .unwrap_or(60);
    let used_keys: i64 = sqlx::query_scalar(&state.db.sql(
        "SELECT COUNT(*) FROM api_keys WHERE billing_account_id=? AND revoked_at IS NULL",
    ))
    .bind(ba_id)
    .fetch_one(&state.db.pool)
    .await
    .unwrap_or(0);

    let (used_storage, seats, used_libraries) = if let Some(org) = &org {
        let org_id = org["id"].as_str().unwrap_or_default();
        let used = sum_org_storage_bytes(&state.db, org_id).await.unwrap_or(0);
        let seats = seat_usage(&state.db, org_id)
            .await
            .unwrap_or_else(|_| json!({"used":0,"included_seats":0}));
        let libraries: i64 = sqlx::query_scalar(&state.db.sql(
            "SELECT COUNT(*) FROM libraries WHERE org_id=?",
        ))
        .bind(org_id)
        .fetch_one(&state.db.pool)
        .await
        .unwrap_or(0);
        (used, seats, libraries)
    } else {
        (0, json!({"used":0,"included_seats":0}), 0)
    };

    Ok(json!({
        "plan_code": plan_code,
        "status": account["status"],
        "read_units": {"used": reads["used"], "limit": reads["limit"]},
        "storage": {"used": used_storage, "limit": storage_limit},
        "seats": {"used": seats["used"], "limit": seats["included_seats"]},
        "libraries": {"used": used_libraries, "limit": library_limit},
        "keys": {"used": used_keys, "limit": key_limit},
        "rpm": rpm,
        "provider_customer_id": account["provider_customer_id"],
        "provider_subscription_id": account["provider_subscription_id"],
    }))
}

// ------------------------------------------------------------- grace lifecycle

pub async fn run_past_due_grace_job(
    state: &AppState,
    now: Option<DateTime<Utc>>,
) -> Result<Value, ApiError> {
    let current = now.unwrap_or_else(Utc::now);
    let mut revoked: Vec<Value> = Vec::new();
    let mut notifications: Vec<Value> = Vec::new();

    let accounts = sqlx::query(&state.db.sql(
        "SELECT id,created_at FROM billing_accounts WHERE status='past_due'",
    ))
    .fetch_all(&state.db.pool)
    .await?;
    for account in accounts {
        let ba_id: String = account.try_get("id").unwrap_or_default();
        let created_at: String = account.try_get("created_at").unwrap_or_default();
        let event_at: Option<String> = sqlx::query_scalar(&state.db.sql(
            "SELECT created_at FROM billing_events
             WHERE billing_account_id=? AND type='admin_plan_change'
             ORDER BY created_at DESC LIMIT 1",
        ))
        .bind(&ba_id)
        .fetch_optional(&state.db.pool)
        .await?;
        let started = event_at
            .as_deref()
            .and_then(parse_utc)
            .or_else(|| parse_utc(&created_at))
            .unwrap_or(current);
        let days = (current.date_naive() - started.date_naive()).num_days();

        for (offset, kind) in [
            (GRACE_DAYS - 7, "T-7"),
            (GRACE_DAYS - 1, "T-1"),
            (GRACE_DAYS, "T-0"),
        ] {
            if days != offset {
                continue;
            }
            let grace_day = current.date_naive().format("%Y-%m-%d").to_string();
            let inserted = sqlx::query(&state.db.sql(
                "INSERT INTO billing_grace_notifications(billing_account_id,kind,grace_day,created_at)
                 VALUES (?,?,?,?) ON CONFLICT(billing_account_id,kind,grace_day) DO NOTHING",
            ))
            .bind(&ba_id)
            .bind(kind)
            .bind(&grace_day)
            .bind(current.to_rfc3339_opts(chrono::SecondsFormat::Secs, false))
            .execute(&state.db.pool)
            .await?;
            if inserted.rows_affected() > 0 {
                notifications.push(json!({"billing_account_id": ba_id, "kind": kind}));
            }
        }

        if days < GRACE_DAYS {
            continue;
        }
        let libraries = sqlx::query(&state.db.sql(
            "SELECT l.id FROM libraries l
             LEFT JOIN organizations o ON o.id=l.org_id
             JOIN organizations owner_org ON owner_org.billing_account_id=?
             WHERE l.id<>? AND l.visibility IN ('private','org')
               AND (o.billing_account_id=? OR l.owner_principal_id=owner_org.owner_principal_id)",
        ))
        .bind(&ba_id)
        .bind(crate::schema::DEFAULT_LIBRARY_ID)
        .bind(&ba_id)
        .fetch_all(&state.db.pool)
        .await?;
        for library in libraries {
            let library_id: String = library.try_get("id").unwrap_or_default();
            let key_count: i64 = sqlx::query_scalar(&state.db.sql(
                "SELECT COUNT(*) FROM api_key_grants WHERE library_id=? AND role='reader'",
            ))
            .bind(&library_id)
            .fetch_one(&state.db.pool)
            .await
            .unwrap_or(0);
            let grant_count: i64 = sqlx::query_scalar(&state.db.sql(
                "SELECT COUNT(*) FROM library_grants WHERE library_id=? AND role='reader'",
            ))
            .bind(&library_id)
            .fetch_one(&state.db.pool)
            .await
            .unwrap_or(0);
            if key_count == 0 && grant_count == 0 {
                continue;
            }
            sqlx::query(&state.db.sql(
                "DELETE FROM api_key_grants WHERE library_id=? AND role='reader'",
            ))
            .bind(&library_id)
            .execute(&state.db.pool)
            .await?;
            sqlx::query(&state.db.sql(
                "DELETE FROM library_grants WHERE library_id=? AND role='reader'",
            ))
            .bind(&library_id)
            .execute(&state.db.pool)
            .await?;
            revoked.push(json!({
                "billing_account_id": ba_id,
                "library_id": library_id,
                "key_grants": key_count,
                "library_grants": grant_count,
            }));
        }
    }

    Ok(json!({"revoked": revoked, "notifications": notifications}))
}

/// Periodic maintenance entry point used by the server loop.
pub async fn billing_maintenance(state: &AppState) -> Result<(), ApiError> {
    let grace = run_past_due_grace_job(state, None).await?;
    for note in grace["notifications"].as_array().into_iter().flatten() {
        tracing::info!(
            billing_account_id = note["billing_account_id"].as_str().unwrap_or_default(),
            kind = note["kind"].as_str().unwrap_or_default(),
            "billing grace notification"
        );
    }
    for row in grace["revoked"].as_array().into_iter().flatten() {
        tracing::info!(
            billing_account_id = row["billing_account_id"].as_str().unwrap_or_default(),
            library_id = row["library_id"].as_str().unwrap_or_default(),
            "billing grace revoked reader grants"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::rate_limit::AccountRateLimiter;
    use secrecy::SecretString;
    use std::sync::Arc;

    async fn test_db() -> Database {
        let db = Database::connect(&SecretString::from("sqlite::memory:".to_owned()))
            .await
            .unwrap();
        crate::schema::initialize(&db).await.unwrap();
        db
    }

    async fn test_state(db: &Database) -> AppState {
        AppState {
            config: Arc::new(Config::from_env().unwrap()),
            db: db.clone(),
            limiter: AccountRateLimiter::new(db.clone()).await.unwrap(),
            embedder: None,
            metrics: Default::default(),
            started_at: String::new(),
        }
    }

    #[test]
    fn read_units_matches_adr_formula() {
        assert_eq!(read_units(0), 1);
        assert_eq!(read_units(1), 1);
        assert_eq!(read_units(10), 1);
        assert_eq!(read_units(11), 2);
        assert_eq!(read_units(21), 3);
    }

    #[tokio::test]
    async fn durable_counter_increments_without_overwriting_from_audit() {
        let db = test_db().await;
        let ba = "ba_test";
        sqlx::query("INSERT INTO billing_accounts(id,owner_type,owner_id,plan_code,status,current_period_start,current_period_end,created_at) VALUES (?,?,?,?,?,?,?,?)")
            .bind(ba).bind("org").bind("org_test").bind("free").bind("active")
            .bind("2026-01-01T00:00:00+00:00").bind("2027-01-01T00:00:00+00:00")
            .bind("2026-01-01T00:00:00+00:00")
            .execute(&db.pool).await.unwrap();
        assert_eq!(record_read_usage(&db, ba, "ma3_context", 3, 200).await.unwrap(), 1);
        assert_eq!(record_read_usage(&db, ba, "ma3_context", 11, 200).await.unwrap(), 2);
        assert_eq!(record_read_usage(&db, ba, "ma3_report", 11, 200).await.unwrap(), 0);
        assert_eq!(record_read_usage(&db, ba, "ma3_case", 1, 500).await.unwrap(), 0);
        assert_eq!(monthly_read_units(&db, ba).await.unwrap(), 3);
        let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM usage_events WHERE billing_account_id=?")
            .bind(ba).fetch_one(&db.pool).await.unwrap();
        assert_eq!(events, 2);
    }

    #[tokio::test]
    async fn enforce_blocks_over_cap_while_observe_keeps_counting() {
        let db = test_db().await;
        let ba = "ba_enforce";
        sqlx::query("INSERT INTO billing_accounts(id,owner_type,owner_id,plan_code,status,current_period_start,current_period_end,created_at) VALUES (?,?,?,?,?,?,?,?)")
            .bind(ba).bind("org").bind("org_missing").bind("free").bind("active")
            .bind("2026-01-01T00:00:00+00:00").bind("2027-01-01T00:00:00+00:00")
            .bind("2026-01-01T00:00:00+00:00")
            .execute(&db.pool).await.unwrap();
        sqlx::query("INSERT INTO quota_overrides(billing_account_id,quota_key,value) VALUES (?,'read_units_per_month',1)")
            .bind(ba).execute(&db.pool).await.unwrap();
        record_read_usage(&db, ba, "ma3_context", 1, 200).await.unwrap();

        let mut config = Config::from_env().unwrap();
        config.read_quota_enforce = false;
        let state = AppState { config: Arc::new(config.clone()), db: db.clone(), limiter: AccountRateLimiter::new(db.clone()).await.unwrap(), embedder: None, metrics: Default::default(), started_at: String::new() };
        assert!(assert_read_allowed(&state, ba).await.is_ok());
        record_read_usage(&db, ba, "ma3_context", 1, 200).await.unwrap();
        assert_eq!(monthly_read_units(&db, ba).await.unwrap(), 2);

        config.read_quota_enforce = true;
        let state = AppState { config: Arc::new(config), db: db.clone(), limiter: AccountRateLimiter::new(db.clone()).await.unwrap(), embedder: None, metrics: Default::default(), started_at: String::new() };
        let error = assert_read_allowed(&state, ba).await.unwrap_err();
        assert_eq!(error.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(error.detail["error"], "read_quota_exceeded");
    }

    #[tokio::test]
    async fn grace_notifies_and_revokes_reader_grants_idempotently() {
        let db = test_db().await;
        let state = test_state(&db).await;
        let pid = "user:grace";
        let reader = "user:grace-reader";
        sqlx::query("INSERT INTO principals(id,kind,display_name,created_at) VALUES (?,'user','Grace','2025-01-01T00:00:00Z')")
            .bind(pid).execute(&db.pool).await.unwrap();
        sqlx::query("INSERT INTO principals(id,kind,display_name,created_at) VALUES (?,'user','Reader','2025-01-01T00:00:00Z')")
            .bind(reader).execute(&db.pool).await.unwrap();
        let org = repo::ensure_personal_org(&db, pid, "Grace").await.unwrap();
        let ba = repo::ensure_org_billing_account(&db, &org, "free").await.unwrap();
        let now = Utc::now();
        let stamp = now.to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
        let library_id = repo::new_id("lib");
        sqlx::query("INSERT INTO libraries(id,org_id,name,visibility,kind,owner_principal_id,write_buffer_hours) VALUES (?,?,?,'private','custom',?,0)")
            .bind(&library_id).bind(&org).bind("Grace Private").bind(pid)
            .execute(&db.pool).await.unwrap();
        let key_id = repo::new_id("key");
        sqlx::query("INSERT INTO api_keys(key_id,key_hash,principal_id,label,created_at) VALUES (?,?,?,?,?)")
            .bind(&key_id).bind(format!("hash-{key_id}")).bind(pid).bind("grace").bind(&stamp)
            .execute(&db.pool).await.unwrap();
        sqlx::query("INSERT INTO api_key_grants(key_id,library_id,role) VALUES (?,?,'reader')")
            .bind(&key_id).bind(&library_id).execute(&db.pool).await.unwrap();
        sqlx::query("INSERT INTO api_key_grants(key_id,library_id,role) VALUES (?,?,'reader')")
            .bind(&key_id).bind(crate::schema::DEFAULT_LIBRARY_ID).execute(&db.pool).await.unwrap();
        sqlx::query("INSERT INTO library_grants(library_id,principal_id,role,created_at) VALUES (?,?,'reader',?)")
            .bind(&library_id).bind(reader).bind(&stamp).execute(&db.pool).await.unwrap();
        let flipped = now - chrono::Duration::days(30);
        sqlx::query("UPDATE billing_accounts SET status='past_due' WHERE id=?")
            .bind(&ba).execute(&db.pool).await.unwrap();
        sqlx::query("INSERT INTO billing_events(id,type,billing_account_id,payload_json,created_at) VALUES (?,'admin_plan_change',?,?,?)")
            .bind(repo::new_id("be")).bind(&ba).bind("{}").bind(flipped.to_rfc3339_opts(chrono::SecondsFormat::Secs, false))
            .execute(&db.pool).await.unwrap();

        let at_t7 = run_past_due_grace_job(&state, Some(flipped + chrono::Duration::days(23))).await.unwrap();
        assert!(at_t7["notifications"].as_array().unwrap().iter().any(|n| n["kind"] == "T-7"));
        assert!(at_t7["revoked"].as_array().unwrap().is_empty());
        let again = run_past_due_grace_job(&state, Some(flipped + chrono::Duration::days(23))).await.unwrap();
        assert!(again["notifications"].as_array().unwrap().is_empty());

        let at_t0 = run_past_due_grace_job(&state, Some(flipped + chrono::Duration::days(30))).await.unwrap();
        assert!(at_t0["revoked"].as_array().unwrap().iter().any(|r| r["library_id"] == library_id));
        let private_roles: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM api_key_grants WHERE key_id=? AND library_id=?")
            .bind(&key_id).bind(&library_id).fetch_one(&db.pool).await.unwrap();
        assert_eq!(private_roles, 0);
        let default_roles: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM api_key_grants WHERE key_id=? AND library_id=?")
            .bind(&key_id).bind(crate::schema::DEFAULT_LIBRARY_ID).fetch_one(&db.pool).await.unwrap();
        assert_eq!(default_roles, 1);
        let second = run_past_due_grace_job(&state, Some(flipped + chrono::Duration::days(31))).await.unwrap();
        assert!(second["revoked"].as_array().unwrap().is_empty());
    }
}

// ------------------------------------------------------------- seat admission

pub fn seat_limit_error(usage: &Value) -> ApiError {
    ApiError::forbidden(json!({
        "error": "seat_limit_exceeded",
        "used": usage["used"],
        "included_seats": usage["included_seats"],
        "upgrade_url": Value::Null,
    }))
}

async fn seat_usage_conn(
    db: &Database,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
) -> Result<Value, ApiError> {
    let org = sqlx::query(&db.sql("SELECT billing_account_id FROM organizations WHERE id=?"))
        .bind(org_id)
        .fetch_optional(&mut *conn)
        .await?;
    let ba_id = org
        .and_then(|row| row.try_get::<Option<String>, _>("billing_account_id").ok().flatten())
        .unwrap_or_default();
    let included_seats: Option<i64> = sqlx::query_scalar(&db.sql(
        "SELECT p.included_seats FROM billing_accounts b JOIN plans p ON p.code=b.plan_code WHERE b.id=?",
    ))
    .bind(&ba_id)
    .fetch_optional(&mut *conn)
    .await?;
    let active: i64 = sqlx::query_scalar(&db.sql(
        "SELECT COUNT(*) FROM org_members WHERE org_id=? AND seat_status='active'",
    ))
    .bind(org_id)
    .fetch_one(&mut *conn)
    .await
    .unwrap_or(0);
    let pending: Option<i64> = sqlx::query_scalar(&db.sql(
        "SELECT CAST(COALESCE(SUM(max_uses - uses_count),0) AS BIGINT) FROM org_invites
         WHERE org_id=? AND revoked_at IS NULL AND uses_count<max_uses
           AND (expires_at IS NULL OR expires_at>?)",
    ))
    .bind(org_id)
    .bind(now_iso())
    .fetch_one(&mut *conn)
    .await?;
    let pending = pending.unwrap_or(0);
    Ok(json!({
        "active_members": active,
        "pending_invite_uses": pending,
        "used": active + pending,
        "included_seats": included_seats.unwrap_or(1),
    }))
}

async fn admit_org_member_inner(
    db: &Database,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    principal_id: &str,
    role: &str,
    alias: Option<&str>,
    invite_id: Option<&str>,
) -> Result<(), ApiError> {
    let org = sqlx::query(&db.sql("SELECT kind FROM organizations WHERE id=?"))
        .bind(org_id)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(org) = org else {
        return Err(ApiError::not_found("organization not found"));
    };
    let kind: String = org.try_get("kind").unwrap_or_default();
    let existing_status: Option<String> = sqlx::query_scalar(&db.sql(
        "SELECT seat_status FROM org_members WHERE org_id=? AND principal_id=?",
    ))
    .bind(org_id)
    .bind(principal_id)
    .fetch_optional(&mut *conn)
    .await?;
    let is_new_seat = existing_status.as_deref() != Some("active");
    let stamp = now_iso();

    if is_new_seat && invite_id.is_none() {
        let usage = seat_usage_conn(db, &mut *conn, org_id).await?;
        let used = usage["used"].as_i64().unwrap_or(0);
        let included = usage["included_seats"].as_i64().unwrap_or(1);
        if kind == "personal" || used >= included {
            return Err(seat_limit_error(&usage));
        }
    }

    if let Some(invite_id) = invite_id {
        let invite = sqlx::query(&db.sql(
            "SELECT id,revoked_at,uses_count,max_uses,expires_at FROM org_invites WHERE id=?",
        ))
        .bind(invite_id)
        .fetch_optional(&mut *conn)
        .await?;
        let valid = invite.as_ref().is_some_and(|row| {
            let revoked: Option<String> =
                row.try_get::<Option<String>, _>("revoked_at").ok().flatten();
            let uses: i64 = row.try_get("uses_count").unwrap_or(0);
            let max_uses: i64 = row.try_get("max_uses").unwrap_or(0);
            let expires: Option<String> =
                row.try_get::<Option<String>, _>("expires_at").ok().flatten();
            revoked.is_none()
                && uses < max_uses
                && expires.as_deref().is_none_or(|value| value > stamp.as_str())
        });
        if !valid {
            return Err(ApiError::new(StatusCode::GONE, "invite is exhausted"));
        }
        if is_new_seat {
            let usage = seat_usage_conn(db, &mut *conn, org_id).await?;
            let used = usage["used"].as_i64().unwrap_or(0);
            let included = usage["included_seats"].as_i64().unwrap_or(1);
            if used > included {
                return Err(seat_limit_error(&usage));
            }
        }
        sqlx::query(&db.sql(
            "UPDATE org_invites SET uses_count=uses_count+1,last_redeemed_at=?,last_redeemed_by=? WHERE id=?",
        ))
        .bind(&stamp)
        .bind(principal_id)
        .bind(invite_id)
        .execute(&mut *conn)
        .await?;
        sqlx::query(&db.sql(
            "INSERT INTO org_invite_redemptions(invite_id,principal_id,redeemed_at) VALUES (?,?,?)
             ON CONFLICT(invite_id,principal_id) DO NOTHING",
        ))
        .bind(invite_id)
        .bind(principal_id)
        .bind(&stamp)
        .execute(&mut *conn)
        .await?;
    }

    sqlx::query(&db.sql(
        "INSERT INTO org_members(org_id,principal_id,role,seat_status,joined_at,alias)
         VALUES (?,?,?,'active',?,?) ON CONFLICT(org_id,principal_id) DO UPDATE SET
           role=excluded.role, seat_status='active', alias=COALESCE(excluded.alias,org_members.alias)",
    ))
    .bind(org_id)
    .bind(principal_id)
    .bind(role)
    .bind(&stamp)
    .bind(alias)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Atomic seat admission. SQLite uses BEGIN IMMEDIATE so concurrent adds cannot
/// oversell; PostgreSQL serializes per organization with an advisory lock.
pub async fn admit_org_member(
    state: &AppState,
    org_id: &str,
    principal_id: &str,
    role: &str,
    alias: Option<&str>,
    invite_id: Option<&str>,
) -> Result<(), ApiError> {
    let mut conn = state.db.pool.acquire().await?;
    let db = &state.db;
    let postgres = db.backend == crate::database::Backend::Postgres;
    sqlx::query(if postgres { "BEGIN" } else { "BEGIN IMMEDIATE" })
        .execute(&mut *conn)
        .await?;
    let result = async {
        if postgres {
            sqlx::query(&db.sql("SELECT pg_advisory_xact_lock(hashtext(?))"))
                .bind(org_id)
                .execute(&mut *conn)
                .await?;
        }
        admit_org_member_inner(db, &mut conn, org_id, principal_id, role, alias, invite_id).await
    }
    .await;
    match result {
        Ok(()) => {
            sqlx::query("COMMIT").execute(&mut *conn).await?;
            Ok(())
        }
        Err(error) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
            Err(error)
        }
    }
}
