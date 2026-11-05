//! Notification email verification (M2-A).
//!
//! A change is stored as a pending row and only applied when the signed-in
//! owner visits the single-use link. Tokens are random, stored as SHA-256
//! hashes, expire after 24 hours and are never written to logs.

use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{Duration, TimeZone, Utc};
use ma3_core::validate::FieldError;
use ma3_store::repo::{email_verifications, users};
use rand::RngCore;
use regex::Regex;

use crate::actor::{Credential, RequestActor};
use crate::context::AppCtx;
use crate::crypto::sha256_hex;
use crate::error::{AppError, AppResult};
use crate::ids::new_id;
use crate::mail::MailLocale;
use crate::ports::Email;

/// Verification link lifetime.
pub const TOKEN_TTL_HOURS: i64 = 24;
/// Sends allowed per user per UTC day.
pub const DAILY_SEND_LIMIT: i64 = 5;

static EMAIL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[^@\s]+@[^@\s]+\.[^@\s]+$").expect("valid email regex"));

fn require_session(who: &RequestActor) -> AppResult<()> {
    match who.credential {
        Credential::Session { .. } => Ok(()),
        _ => Err(AppError::Forbidden),
    }
}

fn normalize_email(raw: &str) -> AppResult<String> {
    let email = raw.trim().to_ascii_lowercase();
    if email.is_empty() || email.chars().count() > 254 || !EMAIL_RE.is_match(&email) {
        return Err(AppError::Validation(vec![FieldError::new(
            "email",
            "must be a valid email address",
        )]));
    }
    Ok(email)
}

fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// How a verification email should be rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationMail {
    pub subject: String,
    pub text: String,
    pub html: String,
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Render the zh-CN / en-US verification message.
pub fn render_verification(locale: MailLocale, link: &str) -> VerificationMail {
    let (subject, text, cta) = match locale {
        MailLocale::ZhCn => (
            "确认 ma3 通知邮箱",
            format!(
                "请打开下面的链接确认你的 ma3 通知邮箱（24 小时内有效，只能使用一次）：{link}\n\n如果这不是你的操作，请忽略这封邮件。"
            ),
            "确认邮箱",
        ),
        MailLocale::EnUs => (
            "Confirm your ma3 notification email",
            format!(
                "Open this link to confirm your ma3 notification email (valid for 24 hours, single use): {link}\n\nIf you did not request this, you can ignore this message."
            ),
            "Confirm email",
        ),
    };
    let html = format!(
        "<!doctype html><html><body><p>{}</p><p><a href=\"{}\">{}</a></p></body></html>",
        escape_html(
            text.split_once(link)
                .map(|(before, _)| before)
                .unwrap_or_default()
        )
        .trim(),
        escape_html(link),
        cta
    );
    VerificationMail {
        subject: subject.to_owned(),
        text,
        html,
    }
}

fn day_start(now: chrono::DateTime<Utc>) -> chrono::DateTime<Utc> {
    let date = now.date_naive();
    Utc.from_utc_datetime(&date.and_hms_opt(0, 0, 0).unwrap_or_else(|| now.naive_utc()))
}

fn seconds_until_tomorrow(now: chrono::DateTime<Utc>) -> u64 {
    let tomorrow = day_start(now) + Duration::days(1);
    (tomorrow - now).num_seconds().max(1) as u64
}

/// Start a notification-email change: validate, rate-limit, store and send.
///
/// The current `users.email` is untouched until [`verify_email`] succeeds.
pub async fn request_verification(
    ctx: &AppCtx,
    who: &RequestActor,
    raw_email: &str,
) -> AppResult<()> {
    require_session(who)?;
    let email = normalize_email(raw_email)?;
    let now = ctx.clock.now();

    let used = email_verifications::count_since(&ctx.pool, who.user_id(), day_start(now)).await?;
    if used >= DAILY_SEND_LIMIT {
        return Err(AppError::RateLimited {
            retry_after_secs: seconds_until_tomorrow(now),
        });
    }

    let token = random_token();
    let token_hash = sha256_hex(&token);
    email_verifications::insert(
        &ctx.pool,
        &new_id("emv_"),
        who.user_id(),
        &email,
        &token_hash,
        now + Duration::hours(TOKEN_TTL_HOURS),
        now,
    )
    .await?;

    let base = ctx.config.public_base_url.as_str().trim_end_matches('/');
    let link = format!("{base}/settings/email/verify?token={token}");
    let locale = users::find_by_id(&ctx.pool, who.user_id())
        .await?
        .map(|user| MailLocale::parse(Some(user.locale.as_str())))
        .unwrap_or(MailLocale::EnUs);
    let rendered = render_verification(locale, &link);
    ctx.mailer
        .send(Email {
            to: vec![email],
            subject: rendered.subject,
            text: rendered.text,
            html: Some(rendered.html),
        })
        .await?;
    Ok(())
}

/// Consume a verification token for the signed-in user and set the email.
pub async fn verify_email(ctx: &AppCtx, who: &RequestActor, token: &str) -> AppResult<String> {
    require_session(who)?;
    let token = token.trim();
    if token.is_empty() {
        return Err(AppError::Validation(vec![FieldError::new(
            "token",
            "must not be empty",
        )]));
    }
    let token_hash = sha256_hex(token);
    let now = ctx.clock.now();

    let Some(row) = email_verifications::find_by_hash(&ctx.pool, &token_hash).await? else {
        return Err(AppError::NotFound);
    };
    if row.user_id != who.user_id() {
        return Err(AppError::Forbidden);
    }
    if row.used_at.is_some() || row.expires_at <= now {
        return Err(AppError::InvalidState(
            "verification link is expired or already used".into(),
        ));
    }

    let mut tx = ctx.pool.begin().await?;
    let Some(consumed) =
        email_verifications::consume(&mut tx, &token_hash, who.user_id(), now).await?
    else {
        return Err(AppError::InvalidState(
            "verification link is expired or already used".into(),
        ));
    };
    users::set_email_in_tx(&mut tx, who.user_id(), &consumed.email).await?;
    tx.commit().await?;
    Ok(consumed.email)
}

/// Latest pending (unused, unexpired) email change for the profile page.
pub async fn pending_email(ctx: &AppCtx, user_id: &str) -> AppResult<Option<String>> {
    Ok(
        email_verifications::pending_for_user(&ctx.pool, user_id, ctx.clock.now())
            .await?
            .map(|row| row.email),
    )
}
