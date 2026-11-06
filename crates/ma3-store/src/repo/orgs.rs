//! Organizations: orgs, members, invites and org-space records.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgConnection, PgPool};

use crate::Result;

/// A row from `orgs`.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct OrgRow {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub created_by: String,
    pub trial_ends_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
}

/// An org the user belongs to, with their role.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct UserOrgRow {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub created_by: String,
    pub trial_ends_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub role: String,
}

/// A member joined with their profile and record count in the org space.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct MemberRow {
    pub user_id: String,
    pub public_id: String,
    pub display_name: String,
    pub role: String,
    pub joined_at: DateTime<Utc>,
    pub records: i64,
}

/// A row from `org_invites`.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct InviteRow {
    pub id: String,
    pub org_id: String,
    pub token_hash: String,
    pub role: String,
    pub max_uses: i32,
    pub uses: i32,
    pub expires_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
}

/// A record shown on an organization overview page.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct OrgRecordRow {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub status: String,
    pub author: String,
    pub created_at: DateTime<Utc>,
}

/// Input for [`create`].
#[derive(Debug, Clone)]
pub struct NewOrg<'a> {
    pub id: &'a str,
    pub space_id: &'a str,
    pub slug: &'a str,
    pub name: &'a str,
    pub created_by: &'a str,
    pub trial_ends_at: DateTime<Utc>,
    pub now: DateTime<Utc>,
}

const ORG_COLUMNS: &str =
    "id, slug::text AS slug, name, created_by, trial_ends_at, created_at, deleted_at";

/// Create the org, its space, the owner membership and the audit row in one
/// transaction.
pub async fn create(pool: &PgPool, new: &NewOrg<'_>) -> Result<OrgRow> {
    let mut tx = pool.begin().await?;
    let org = sqlx::query_as::<_, OrgRow>(&format!(
        r#"
        INSERT INTO orgs (id, slug, name, created_by, trial_ends_at, created_at)
        VALUES ($1, $2::citext, $3, $4, $5, $6)
        RETURNING {ORG_COLUMNS}
        "#
    ))
    .bind(new.id)
    .bind(new.slug)
    .bind(new.name)
    .bind(new.created_by)
    .bind(new.trial_ends_at)
    .bind(new.now)
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO spaces (id, kind, owner_org_id, created_at) VALUES ($1, 'org', $2, $3)",
    )
    .bind(new.space_id)
    .bind(new.id)
    .bind(new.now)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO org_members (org_id, user_id, role, joined_at) VALUES ($1, $2, 'owner', $3)",
    )
    .bind(new.id)
    .bind(new.created_by)
    .bind(new.now)
    .execute(&mut *tx)
    .await?;

    audit_on(
        &mut tx,
        new.created_by,
        "org.create",
        new.id,
        &serde_json::json!({"slug": new.slug}),
        new.now,
    )
    .await?;

    tx.commit().await?;
    Ok(org)
}

/// Record an administrative audit row.
pub async fn audit(
    pool: &PgPool,
    actor_id: &str,
    action: &str,
    target: &str,
    detail: &Value,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO admin_audit (actor_id, action, target, detail, created_at) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(actor_id)
    .bind(action)
    .bind(target)
    .bind(detail)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

/// Record an administrative audit row inside a transaction.
pub async fn audit_in_tx(
    conn: &mut PgConnection,
    actor_id: &str,
    action: &str,
    target: &str,
    detail: &Value,
    now: DateTime<Utc>,
) -> Result<()> {
    audit_on(conn, actor_id, action, target, detail, now).await
}

async fn audit_on(
    conn: &mut PgConnection,
    actor_id: &str,
    action: &str,
    target: &str,
    detail: &Value,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO admin_audit (actor_id, action, target, detail, created_at) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(actor_id)
    .bind(action)
    .bind(target)
    .bind(detail)
    .bind(now)
    .execute(conn)
    .await?;
    Ok(())
}

/// Find an org by id (including deleted).
pub async fn find_by_id(pool: &PgPool, id: &str) -> Result<Option<OrgRow>> {
    sqlx::query_as::<_, OrgRow>(&format!("SELECT {ORG_COLUMNS} FROM orgs WHERE id = $1"))
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// Find an org by slug (deleted orgs are excluded).
pub async fn find_by_slug(pool: &PgPool, slug: &str) -> Result<Option<OrgRow>> {
    sqlx::query_as::<_, OrgRow>(&format!(
        "SELECT {ORG_COLUMNS} FROM orgs WHERE slug = $1::citext AND deleted_at IS NULL"
    ))
    .bind(slug)
    .fetch_optional(pool)
    .await
}

/// Every live org the user belongs to, in creation order.
pub async fn list_for_user(pool: &PgPool, user_id: &str) -> Result<Vec<UserOrgRow>> {
    sqlx::query_as::<_, UserOrgRow>(
        r#"
        SELECT o.id, o.slug::text AS slug, o.name, o.created_by, o.trial_ends_at,
               o.created_at, o.deleted_at, m.role
        FROM org_members m
        JOIN orgs o ON o.id = m.org_id
        WHERE m.user_id = $1 AND o.deleted_at IS NULL
        ORDER BY o.created_at, o.id
        "#,
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
}

/// Number of live organizations (self-host single-org rule).
pub async fn count_live(pool: &PgPool) -> Result<i64> {
    sqlx::query_scalar("SELECT count(*) FROM orgs WHERE deleted_at IS NULL")
        .fetch_one(pool)
        .await
}

/// The org's space id.
pub async fn space_id(pool: &PgPool, org_id: &str) -> Result<Option<String>> {
    sqlx::query_scalar("SELECT id FROM spaces WHERE kind = 'org' AND owner_org_id = $1")
        .bind(org_id)
        .fetch_optional(pool)
        .await
}

/// The user's role in the org, if a member.
pub async fn member_role(pool: &PgPool, org_id: &str, user_id: &str) -> Result<Option<String>> {
    sqlx::query_scalar("SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2")
        .bind(org_id)
        .bind(user_id)
        .fetch_optional(pool)
        .await
}

/// Add a member. Returns `false` when the user was already a member.
pub async fn insert_member(
    pool: &PgPool,
    org_id: &str,
    user_id: &str,
    role: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let result = sqlx::query(
        r#"
        INSERT INTO org_members (org_id, user_id, role, joined_at)
        VALUES ($1, $2, $3, $4)
        ON CONFLICT (org_id, user_id) DO NOTHING
        "#,
    )
    .bind(org_id)
    .bind(user_id)
    .bind(role)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Members with their profile and org-space record counts.
pub async fn list_members(pool: &PgPool, org_id: &str) -> Result<Vec<MemberRow>> {
    sqlx::query_as::<_, MemberRow>(
        r#"
        SELECT m.user_id, u.public_id, u.display_name, m.role, m.joined_at,
               (SELECT count(*) FROM records r
                JOIN spaces s ON s.id = r.space_id
                WHERE s.owner_org_id = m.org_id AND r.author_id = m.user_id
                  AND r.status <> 'hidden') AS records
        FROM org_members m
        JOIN users u ON u.id = m.user_id
        WHERE m.org_id = $1
        ORDER BY m.joined_at, m.user_id
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

/// Number of owners in the org.
pub async fn owner_count(pool: &PgPool, org_id: &str) -> Result<i64> {
    sqlx::query_scalar("SELECT count(*) FROM org_members WHERE org_id = $1 AND role = 'owner'")
        .bind(org_id)
        .fetch_one(pool)
        .await
}

/// Change a member's role. Returns `false` when the member does not exist.
pub async fn set_role(pool: &PgPool, org_id: &str, user_id: &str, role: &str) -> Result<bool> {
    let result = sqlx::query("UPDATE org_members SET role = $3 WHERE org_id = $1 AND user_id = $2")
        .bind(org_id)
        .bind(user_id)
        .bind(role)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Remove a member. Returns `false` when the member does not exist.
pub async fn remove_member(pool: &PgPool, org_id: &str, user_id: &str) -> Result<bool> {
    let result = sqlx::query("DELETE FROM org_members WHERE org_id = $1 AND user_id = $2")
        .bind(org_id)
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Insert an invite (only the hash is stored).
#[allow(clippy::too_many_arguments)]
pub async fn insert_invite(
    pool: &PgPool,
    id: &str,
    org_id: &str,
    token_hash: &str,
    role: &str,
    max_uses: i32,
    expires_at: Option<DateTime<Utc>>,
    created_by: &str,
    now: DateTime<Utc>,
) -> Result<InviteRow> {
    sqlx::query_as::<_, InviteRow>(
        r#"
        INSERT INTO org_invites
            (id, org_id, token_hash, role, max_uses, expires_at, created_by, created_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        RETURNING id, org_id, token_hash, role, max_uses, uses, expires_at, revoked_at,
                  created_by, created_at
        "#,
    )
    .bind(id)
    .bind(org_id)
    .bind(token_hash)
    .bind(role)
    .bind(max_uses)
    .bind(expires_at)
    .bind(created_by)
    .bind(now)
    .fetch_one(pool)
    .await
}

/// Find an invite by its token hash.
pub async fn find_invite_by_hash(pool: &PgPool, token_hash: &str) -> Result<Option<InviteRow>> {
    sqlx::query_as::<_, InviteRow>(
        r#"
        SELECT id, org_id, token_hash, role, max_uses, uses, expires_at, revoked_at,
               created_by, created_at
        FROM org_invites WHERE token_hash = $1
        "#,
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await
}

/// Invites created for the org, newest first.
pub async fn list_invites(pool: &PgPool, org_id: &str) -> Result<Vec<InviteRow>> {
    sqlx::query_as::<_, InviteRow>(
        r#"
        SELECT id, org_id, token_hash, role, max_uses, uses, expires_at, revoked_at,
               created_by, created_at
        FROM org_invites
        WHERE org_id = $1
        ORDER BY created_at DESC, id
        "#,
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
}

/// Revoke an invite. Returns `false` when it does not belong to the org.
pub async fn revoke_invite(
    pool: &PgPool,
    org_id: &str,
    invite_id: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let result = sqlx::query(
        "UPDATE org_invites SET revoked_at = $3 \
         WHERE id = $1 AND org_id = $2 AND revoked_at IS NULL",
    )
    .bind(invite_id)
    .bind(org_id)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Atomically consume one use of an invite.
///
/// Returns the updated row, or `None` when the invite is revoked, expired, or
/// already at `max_uses`. The single `UPDATE … WHERE` is what makes concurrent
/// accepts on the last remaining use resolve to exactly one winner.
pub async fn consume_invite(
    pool: &PgPool,
    invite_id: &str,
    now: DateTime<Utc>,
) -> Result<Option<InviteRow>> {
    sqlx::query_as::<_, InviteRow>(
        r#"
        UPDATE org_invites
        SET uses = uses + 1
        WHERE id = $1
          AND revoked_at IS NULL
          AND uses < max_uses
          AND (expires_at IS NULL OR expires_at > $2)
        RETURNING id, org_id, token_hash, role, max_uses, uses, expires_at, revoked_at,
                  created_by, created_at
        "#,
    )
    .bind(invite_id)
    .bind(now)
    .fetch_optional(pool)
    .await
}

/// Rename an org (the slug is immutable in 2.0).
pub async fn rename(pool: &PgPool, org_id: &str, name: &str) -> Result<bool> {
    let result = sqlx::query("UPDATE orgs SET name = $2 WHERE id = $1 AND deleted_at IS NULL")
        .bind(org_id)
        .bind(name)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Recent records visible to the viewer in one space.
pub async fn recent_records(
    pool: &PgPool,
    space_id: &str,
    viewer_id: &str,
    limit: i64,
) -> Result<Vec<OrgRecordRow>> {
    sqlx::query_as::<_, OrgRecordRow>(
        r#"
        SELECT r.id, r.title, r.summary, r.status, u.display_name AS author, r.created_at
        FROM records r
        JOIN users u ON u.id = r.author_id
        WHERE r.space_id = $1
          AND (r.status = 'published'
               OR (r.status IN ('pending', 'hidden') AND r.author_id = $2))
        ORDER BY r.created_at DESC, r.id
        LIMIT $3
        "#,
    )
    .bind(space_id)
    .bind(viewer_id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// One organization with its subscription projection for the admin list.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AdminOrgRow {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub trial_ends_at: Option<DateTime<Utc>>,
    pub plan: Option<String>,
    pub billing_mode: Option<String>,
    pub seats: Option<i32>,
    pub status: Option<String>,
    pub current_period_end: Option<DateTime<Utc>>,
    pub provider: Option<String>,
    pub provider_subscription_id: Option<String>,
    pub provider_customer_id: Option<String>,
    pub members: i64,
}

/// All live organizations, optionally filtered by a slug fragment.
pub async fn admin_list(pool: &PgPool, search: Option<&str>) -> Result<Vec<AdminOrgRow>> {
    sqlx::query_as::<_, AdminOrgRow>(
        r#"
        SELECT o.id, o.slug::text AS slug, o.name, o.created_at, o.trial_ends_at,
               s.plan, s.billing_mode, s.seats, s.status, s.current_period_end,
               s.provider, s.provider_subscription_id, s.provider_customer_id,
               (SELECT count(*) FROM org_members m WHERE m.org_id = o.id) AS members
        FROM orgs o
        LEFT JOIN subscriptions s ON s.org_id = o.id
        WHERE o.deleted_at IS NULL
          AND ($1::text IS NULL OR o.slug::text ILIKE '%' || $1 || '%')
        ORDER BY o.created_at, o.id
        "#,
    )
    .bind(search.filter(|value| !value.trim().is_empty()))
    .fetch_all(pool)
    .await
}

/// One organization with its subscription projection (admin detail).
pub async fn admin_org(pool: &PgPool, slug: &str) -> Result<Option<AdminOrgRow>> {
    sqlx::query_as::<_, AdminOrgRow>(
        r#"
        SELECT o.id, o.slug::text AS slug, o.name, o.created_at, o.trial_ends_at,
               s.plan, s.billing_mode, s.seats, s.status, s.current_period_end,
               s.provider, s.provider_subscription_id, s.provider_customer_id,
               (SELECT count(*) FROM org_members m WHERE m.org_id = o.id) AS members
        FROM orgs o
        LEFT JOIN subscriptions s ON s.org_id = o.id
        WHERE o.deleted_at IS NULL AND o.slug = $1::citext
        "#,
    )
    .bind(slug)
    .fetch_optional(pool)
    .await
}

/// Set an organization's trial end.
pub async fn set_trial_ends_at(
    pool: &PgPool,
    org_id: &str,
    trial_ends_at: Option<DateTime<Utc>>,
) -> Result<bool> {
    let result =
        sqlx::query("UPDATE orgs SET trial_ends_at = $2 WHERE id = $1 AND deleted_at IS NULL")
            .bind(org_id)
            .bind(trial_ends_at)
            .execute(pool)
            .await?;
    Ok(result.rows_affected() == 1)
}
