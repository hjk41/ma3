//! User feedback: submission, personal history and the admin queue (M5).
//!
//! Feedback is independent of write permissions: read-only credentials and
//! browser sessions may submit it, while banned accounts may not.

use std::str::FromStr;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use ma3_core::secrets::{self, FieldFinding};
use ma3_core::validate::FieldError;
use ma3_store::repo::feedback as feedback_repo;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};
use crate::ids;
use crate::rate;

const DAILY_LIMIT: i32 = 20;
const MESSAGE_MAX: usize = 4_000;
const TEXT_MAX: usize = 2_000;

/// Feedback category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackKind {
    SearchMiss,
    Feature,
    Bug,
    Other,
}

impl FeedbackKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FeedbackKind::SearchMiss => "search_miss",
            FeedbackKind::Feature => "feature",
            FeedbackKind::Bug => "bug",
            FeedbackKind::Other => "other",
        }
    }
}

impl FromStr for FeedbackKind {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "search_miss" => Ok(Self::SearchMiss),
            "feature" => Ok(Self::Feature),
            "bug" => Ok(Self::Bug),
            "other" => Ok(Self::Other),
            _ => Err(()),
        }
    }
}

/// Where a submission originated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedbackSource {
    Mcp,
    Web,
}

impl FeedbackSource {
    pub fn as_str(self) -> &'static str {
        match self {
            FeedbackSource::Mcp => "mcp",
            FeedbackSource::Web => "web",
        }
    }
}

/// Processing state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackStatus {
    New,
    Planned,
    Done,
    Declined,
}

impl FeedbackStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            FeedbackStatus::New => "new",
            FeedbackStatus::Planned => "planned",
            FeedbackStatus::Done => "done",
            FeedbackStatus::Declined => "declined",
        }
    }

    fn resolves(self) -> bool {
        matches!(self, FeedbackStatus::Done | FeedbackStatus::Declined)
    }
}

impl FromStr for FeedbackStatus {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "new" => Ok(Self::New),
            "planned" => Ok(Self::Planned),
            "done" => Ok(Self::Done),
            "declined" => Ok(Self::Declined),
            _ => Err(()),
        }
    }
}

/// The MCP / web wire input for one submission.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FeedbackRequest {
    pub kind: FeedbackKind,
    #[schemars(length(min = 1, max = 4000))]
    pub message: String,
    /// The query that did not help (`search_miss`).
    #[serde(default)]
    #[schemars(length(max = 2000))]
    pub query: Option<String>,
    /// What the caller expected to find (`search_miss`).
    #[serde(default)]
    #[schemars(length(max = 2000))]
    pub expected: Option<String>,
    /// Optional `search_id` returned by `ma3_search`.
    #[serde(default)]
    pub search_id: Option<String>,
}

/// A validated submission ready to store.
#[derive(Debug, Clone)]
pub struct FeedbackInput {
    pub source: FeedbackSource,
    pub kind: FeedbackKind,
    pub message: String,
    pub query: Option<String>,
    pub expected: Option<String>,
    pub search_id: Option<String>,
    pub context: Value,
}

/// The result returned to MCP and web callers.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FeedbackResult {
    pub feedback_id: String,
    pub status: String,
    pub url: String,
}

/// A stored feedback item.
#[derive(Debug, Clone)]
pub struct Feedback {
    pub id: String,
    pub user_id: String,
    pub source: String,
    pub kind: String,
    pub message: String,
    pub query: Option<String>,
    pub expected: Option<String>,
    pub search_id: Option<String>,
    pub context: Value,
    pub status: String,
    pub admin_note: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
    pub submitter_display_name: Option<String>,
    pub submitter_public_id: Option<String>,
}

impl From<feedback_repo::FeedbackRow> for Feedback {
    fn from(row: feedback_repo::FeedbackRow) -> Self {
        Self {
            id: row.id,
            user_id: row.user_id,
            source: row.source,
            kind: row.kind,
            message: row.message,
            query: row.query,
            expected: row.expected,
            search_id: row.search_id,
            context: row.context,
            status: row.status,
            admin_note: row.admin_note,
            created_at: row.created_at,
            updated_at: row.updated_at,
            resolved_at: row.resolved_at,
            submitter_display_name: None,
            submitter_public_id: None,
        }
    }
}

impl From<feedback_repo::AdminFeedbackRow> for Feedback {
    fn from(row: feedback_repo::AdminFeedbackRow) -> Self {
        Self {
            id: row.id,
            user_id: row.user_id,
            source: row.source,
            kind: row.kind,
            message: row.message,
            query: row.query,
            expected: row.expected,
            search_id: row.search_id,
            context: row.context,
            status: row.status,
            admin_note: row.admin_note,
            created_at: row.created_at,
            updated_at: row.updated_at,
            resolved_at: row.resolved_at,
            submitter_display_name: Some(row.submitter_display_name),
            submitter_public_id: Some(row.submitter_public_id),
        }
    }
}

/// Admin queue filters.
#[derive(Debug, Clone, Copy)]
pub struct AdminFeedbackFilter {
    pub status: Option<FeedbackStatus>,
    pub kind: Option<FeedbackKind>,
    pub limit: i64,
    pub offset: i64,
}

impl Default for AdminFeedbackFilter {
    fn default() -> Self {
        Self {
            status: None,
            kind: None,
            limit: 50,
            offset: 0,
        }
    }
}

/// Submit feedback after validation, secret detection and the daily limit.
pub async fn submit(
    ctx: &AppCtx,
    who: &RequestActor,
    input: FeedbackInput,
) -> AppResult<FeedbackResult> {
    who.ensure_active()?;

    let message = validate_text("message", &input.message, Some(1), MESSAGE_MAX)?;
    let query = validate_optional_text("query", input.query.as_deref(), TEXT_MAX)?;
    let expected = validate_optional_text("expected", input.expected.as_deref(), TEXT_MAX)?;

    let mut findings = Vec::new();
    scan_field(&mut findings, "message", &message);
    if let Some(query) = &query {
        scan_field(&mut findings, "query", query);
    }
    if let Some(expected) = &expected {
        scan_field(&mut findings, "expected", expected);
    }
    if !findings.is_empty() {
        crate::metrics::secret_rejection();
        return Err(AppError::SecretDetected(findings));
    }

    let now = ctx.clock.now();
    let bucket = day_bucket("feedback", now);
    let count = rate::incr(
        ctx,
        &format!("user:{}", who.user_id()),
        &bucket,
        1,
        now + ChronoDuration::days(2),
    )
    .await?;
    if count > DAILY_LIMIT {
        crate::metrics::rate_limited("feedback");
        return Err(AppError::RateLimited {
            retry_after_secs: seconds_until_next_day(now),
        });
    }

    let search_id = sanitize_search_id(input.search_id.as_deref());
    let id = ids::new_id("fb_");
    let row = feedback_repo::insert(
        &ctx.pool,
        &feedback_repo::NewFeedback {
            id: &id,
            user_id: who.user_id(),
            source: input.source.as_str(),
            kind: input.kind.as_str(),
            message: &message,
            query: query.as_deref(),
            expected: expected.as_deref(),
            search_id: search_id.as_deref(),
            context: &input.context,
            created_at: now,
        },
    )
    .await?;
    crate::metrics::feedback_submission(input.kind.as_str(), input.source.as_str());

    Ok(FeedbackResult {
        feedback_id: row.id,
        status: row.status,
        url: feedback_url(ctx),
    })
}

/// The caller's own feedback, newest first.
pub async fn list_mine(ctx: &AppCtx, who: &RequestActor, limit: i64) -> AppResult<Vec<Feedback>> {
    who.ensure_active()?;
    Ok(
        feedback_repo::list_by_user(&ctx.pool, who.user_id(), limit.clamp(1, 200))
            .await?
            .into_iter()
            .map(Feedback::from)
            .collect(),
    )
}

/// Admin queue with optional status / kind filters and paging.
pub async fn admin_list(
    ctx: &AppCtx,
    who: &RequestActor,
    filter: AdminFeedbackFilter,
) -> AppResult<Vec<Feedback>> {
    require_admin(ctx, who)?;
    let status = filter.status.map(FeedbackStatus::as_str);
    let kind = filter.kind.map(FeedbackKind::as_str);
    Ok(feedback_repo::admin_list(
        &ctx.pool,
        status,
        kind,
        filter.limit.clamp(1, 200),
        filter.offset.max(0),
    )
    .await?
    .into_iter()
    .map(Feedback::from)
    .collect())
}

/// Load one feedback item for an administrator.
pub async fn admin_get(ctx: &AppCtx, who: &RequestActor, id: &str) -> AppResult<Feedback> {
    require_admin(ctx, who)?;
    feedback_repo::get(&ctx.pool, id)
        .await?
        .map(Feedback::from)
        .ok_or(AppError::NotFound)
}

/// Set status, reply and resolution time for one item.
pub async fn admin_update(
    ctx: &AppCtx,
    who: &RequestActor,
    id: &str,
    status: FeedbackStatus,
    admin_note: Option<&str>,
) -> AppResult<Feedback> {
    require_admin(ctx, who)?;
    let before = feedback_repo::get(&ctx.pool, id)
        .await?
        .ok_or(AppError::NotFound)?;
    let now = ctx.clock.now();
    let resolved_at = if status.resolves() { Some(now) } else { None };
    let note = admin_note.map(str::trim).filter(|note| !note.is_empty());
    let updated = feedback_repo::update(&ctx.pool, id, status.as_str(), note, resolved_at, now)
        .await?
        .map(Feedback::from)
        .ok_or(AppError::NotFound)?;

    if status.resolves() && before.status != status.as_str() {
        let has_verified_email = ma3_store::repo::users::find_by_id(&ctx.pool, &before.user_id)
            .await?
            .and_then(|user| user.email)
            .is_some_and(|email| !email.trim().is_empty());
        if has_verified_email {
            crate::jobs::enqueue_feedback_notify(&ctx.pool, &before.id, status.as_str(), now)
                .await?;
        }
    }

    Ok(updated)
}

fn require_admin(ctx: &AppCtx, who: &RequestActor) -> AppResult<()> {
    if ctx.config.is_platform_admin(who.user_id()) && who.actor.is_platform_admin {
        Ok(())
    } else {
        Err(AppError::NotFound)
    }
}

fn feedback_url(ctx: &AppCtx) -> String {
    format!(
        "{}/feedback",
        ctx.config.public_base_url.as_str().trim_end_matches('/')
    )
}

fn validate_text(field: &str, value: &str, min: Option<usize>, max: usize) -> AppResult<String> {
    let trimmed = value.trim();
    let length = trimmed.chars().count();
    if min.is_some_and(|min| length < min) || length > max {
        let message = match min {
            Some(min) => format!("must be {min}..={max} characters"),
            None => format!("must be at most {max} characters"),
        };
        return Err(AppError::Validation(vec![FieldError::new(field, message)]));
    }
    Ok(trimmed.to_owned())
}

fn validate_optional_text(
    field: &str,
    value: Option<&str>,
    max: usize,
) -> AppResult<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > max {
        return Err(AppError::Validation(vec![FieldError::new(
            field,
            format!("must be at most {max} characters"),
        )]));
    }
    Ok(Some(trimmed.to_owned()))
}

fn scan_field(findings: &mut Vec<FieldFinding>, field: &str, text: &str) {
    for finding in secrets::scan(text) {
        findings.push(FieldFinding {
            field_path: field.to_owned(),
            category: finding.category,
        });
    }
}

/// Accept only `srch_` ids that could have been issued by `ma3_search`.
///
/// Caller-controlled input is stored as `NULL` when it does not match instead
/// of rejecting the whole feedback submission.
fn sanitize_search_id(raw: Option<&str>) -> Option<String> {
    let value = raw.map(str::trim).filter(|value| !value.is_empty())?;
    if value.len() > 64 {
        return None;
    }
    let suffix = value.strip_prefix("srch_")?;
    if suffix.is_empty()
        || !suffix
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
    {
        return None;
    }
    Some(value.to_owned())
}

fn day_bucket(prefix: &str, at: DateTime<Utc>) -> String {
    format!("{prefix}:{}", at.format("%Y%m%d"))
}

fn seconds_until_next_day(now: DateTime<Utc>) -> u64 {
    let next = now
        .date_naive()
        .succ_opt()
        .and_then(|day| day.and_hms_opt(0, 0, 0))
        .map(|naive| DateTime::from_naive_utc_and_offset(naive, Utc))
        .unwrap_or(now + ChronoDuration::days(1));
    u64::try_from((next - now).num_seconds())
        .unwrap_or(1)
        .max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_ids_are_only_accepted_when_well_formed() {
        assert_eq!(
            sanitize_search_id(Some("srch_abc123")).as_deref(),
            Some("srch_abc123")
        );
        assert_eq!(sanitize_search_id(Some("srch_ABC")), None);
        assert_eq!(sanitize_search_id(Some("other_abc")), None);
        assert_eq!(sanitize_search_id(Some("srch_")), None);
        assert_eq!(sanitize_search_id(Some("")), None);
        let long = format!("srch_{}", "a".repeat(60));
        assert_eq!(sanitize_search_id(Some(&long)), None);
    }
}
