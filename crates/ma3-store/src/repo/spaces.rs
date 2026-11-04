//! Spaces and the per-user view needed by the authorization policy.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::Result;

/// The Commons space id (seeded by `0001_init.sql`).
pub const COMMONS_SPACE_ID: &str = "commons";

/// A space joined with what the given user needs for `authorize()`.
#[derive(Debug, Clone, PartialEq)]
pub struct SpaceRow {
    pub id: String,
    pub kind: String,
    pub owner_user_id: Option<String>,
    pub owner_org_id: Option<String>,
    /// Org slug / name for org spaces (display, `space` argument resolution).
    pub org_slug: Option<String>,
    pub org_name: Option<String>,
    /// The user's role in the owning org (`owner` / `member`), if any.
    pub actor_role: Option<String>,
    /// Inputs for `ma3_core::quota::org_state`.
    pub org_trial_ends_at: Option<DateTime<Utc>>,
    pub sub_plan: Option<String>,
    pub sub_billing_mode: Option<String>,
    pub sub_status: Option<String>,
    pub sub_current_period_end: Option<DateTime<Utc>>,
    pub sub_seats: Option<i32>,
}

/// All spaces the user could possibly read: Commons, their personal space and
/// the spaces of orgs they belong to (not deleted). The policy layer still
/// decides; this only bounds the candidate set.
pub async fn candidate_spaces_for_user(pool: &PgPool, user_id: &str) -> Result<Vec<SpaceRow>> {
    let rows = sqlx::query_as!(
        SpaceRow,
        r#"
        SELECT s.id, s.kind, s.owner_user_id, s.owner_org_id,
               o.slug::text AS org_slug, o.name AS "org_name?",
               m.role AS "actor_role?",
               o.trial_ends_at AS "org_trial_ends_at?",
               sub.plan AS "sub_plan?", sub.billing_mode AS "sub_billing_mode?",
               sub.status AS "sub_status?", sub.current_period_end AS "sub_current_period_end?",
               sub.seats AS "sub_seats?"
        FROM spaces s
        LEFT JOIN orgs o ON o.id = s.owner_org_id AND o.deleted_at IS NULL
        LEFT JOIN org_members m ON m.org_id = s.owner_org_id AND m.user_id = $1
        LEFT JOIN subscriptions sub ON sub.org_id = s.owner_org_id
        WHERE s.kind = 'commons'
           OR (s.kind = 'personal' AND s.owner_user_id = $1)
           OR (s.kind = 'org' AND m.user_id IS NOT NULL AND o.id IS NOT NULL)
        ORDER BY CASE s.kind WHEN 'personal' THEN 0 WHEN 'org' THEN 1 ELSE 2 END, s.id
        "#,
        user_id,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// One space as seen by `user_id` (role is NULL when not a member).
pub async fn space_for_user(
    pool: &PgPool,
    space_id: &str,
    user_id: &str,
) -> Result<Option<SpaceRow>> {
    let row = sqlx::query_as!(
        SpaceRow,
        r#"
        SELECT s.id, s.kind, s.owner_user_id, s.owner_org_id,
               o.slug::text AS org_slug, o.name AS "org_name?",
               m.role AS "actor_role?",
               o.trial_ends_at AS "org_trial_ends_at?",
               sub.plan AS "sub_plan?", sub.billing_mode AS "sub_billing_mode?",
               sub.status AS "sub_status?", sub.current_period_end AS "sub_current_period_end?",
               sub.seats AS "sub_seats?"
        FROM spaces s
        LEFT JOIN orgs o ON o.id = s.owner_org_id AND o.deleted_at IS NULL
        LEFT JOIN org_members m ON m.org_id = s.owner_org_id AND m.user_id = $2
        LEFT JOIN subscriptions sub ON sub.org_id = s.owner_org_id
        WHERE s.id = $1
        "#,
        space_id,
        user_id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

/// The user's personal space id, if created.
pub async fn personal_space_id(pool: &PgPool, user_id: &str) -> Result<Option<String>> {
    let id = sqlx::query_scalar!(
        "SELECT id FROM spaces WHERE kind = 'personal' AND owner_user_id = $1",
        user_id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(id)
}

/// Create the user's personal space if missing; returns its id. Idempotent.
pub async fn ensure_personal_space(pool: &PgPool, user_id: &str, new_id: &str) -> Result<String> {
    sqlx::query!(
        r#"
        INSERT INTO spaces (id, kind, owner_user_id)
        VALUES ($1, 'personal', $2)
        ON CONFLICT (owner_user_id) WHERE kind = 'personal' DO NOTHING
        "#,
        new_id,
        user_id,
    )
    .execute(pool)
    .await?;
    let id = personal_space_id(pool, user_id)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    Ok(id)
}
