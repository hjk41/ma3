//! Billing notification emails (architecture §9.7).
//!
//! Templates are short, factual format strings so they can be rendered in
//! tests without a template engine. Each message includes the organization,
//! its state, the relevant date and a link to the billing page.

use ma3_core::model::OrgState;
use ma3_store::repo::jobs::Job;
use serde_json::Value;

use crate::billing;
use crate::context::AppCtx;
use crate::ports::{Email, MailError};

/// Locale used for a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailLocale {
    ZhCn,
    EnUs,
}

impl MailLocale {
    /// Parse a stored user locale, falling back to `en-US`.
    pub fn parse(raw: Option<&str>) -> Self {
        match raw {
            Some(value) if value.to_ascii_lowercase().starts_with("zh") => Self::ZhCn,
            _ => Self::EnUs,
        }
    }
}

/// Values available to every template.
#[derive(Debug, Clone)]
pub struct MailContext {
    pub org_name: String,
    pub org_slug: String,
    pub state: OrgState,
    pub date: String,
    pub seats: Option<u32>,
    pub billing_url: String,
}

impl MailContext {
    /// Build the context for an org and notification date.
    pub fn new(
        base_url: &str,
        org_name: &str,
        org_slug: &str,
        state: OrgState,
        date: &str,
        seats: Option<u32>,
    ) -> Self {
        Self {
            org_name: org_name.to_owned(),
            org_slug: org_slug.to_owned(),
            state,
            date: date.to_owned(),
            seats,
            billing_url: format!("{}/orgs/{org_slug}/billing", base_url.trim_end_matches('/')),
        }
    }
}

/// A rendered email body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedMail {
    pub subject: String,
    pub text: String,
    pub html: String,
}

fn state_label(locale: MailLocale, state: OrgState) -> &'static str {
    match (locale, state) {
        (MailLocale::ZhCn, OrgState::Trialing) => "试用中",
        (MailLocale::ZhCn, OrgState::Active) => "生效中",
        (MailLocale::ZhCn, OrgState::PastDue) => "逾期",
        (MailLocale::ZhCn, OrgState::ReadOnly) => "只读",
        (MailLocale::EnUs, OrgState::Trialing) => "trial",
        (MailLocale::EnUs, OrgState::Active) => "active",
        (MailLocale::EnUs, OrgState::PastDue) => "past due",
        (MailLocale::EnUs, OrgState::ReadOnly) => "read-only",
    }
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn html_body(locale: MailLocale, subject: &str, body: &str, billing_url: &str) -> String {
    let cta = match locale {
        MailLocale::ZhCn => "管理账单",
        MailLocale::EnUs => "Manage billing",
    };
    format!(
        "<!doctype html><html><body><h2>{}</h2><p>{}</p><p><a href=\"{}\">{}</a></p></body></html>",
        escape_html(subject),
        escape_html(body),
        escape_html(billing_url),
        cta
    )
}

/// Render a notification template in `locale`, or `None` for an unknown name.
pub fn render(template: &str, locale: MailLocale, ctx: &MailContext) -> Option<RenderedMail> {
    let state = state_label(locale, ctx.state);
    let org = &ctx.org_name;
    let date = &ctx.date;
    let link = &ctx.billing_url;
    let (subject, text) = match (template, locale) {
        ("trial_ending_3d", MailLocale::ZhCn) => (
            format!("ma3 团队试用将在 3 天后结束 — {org}"),
            format!(
                "{org} 的 ma3 团队试用将于 {date} 结束（当前状态：{state}）。试用结束后组织空间将变为只读，记录仍可搜索和导出。要保留写入权限，请开通 Team 计划：{link}"
            ),
        ),
        ("trial_ending_3d", MailLocale::EnUs) => (
            format!("Your ma3 team trial ends in 3 days — {org}"),
            format!(
                "The ma3 team trial for {org} ends on {date} (current state: {state}). The organization becomes read-only afterwards; records stay searchable and exportable. Subscribe to keep writing: {link}"
            ),
        ),
        ("trial_ended", MailLocale::ZhCn) => (
            format!("ma3 团队试用已结束 — {org}"),
            format!(
                "{org} 的 ma3 团队试用已于 {date} 结束，组织空间现为{state}。记录不会被删除，仍可搜索和导出。开通 Team 计划可恢复写入：{link}"
            ),
        ),
        ("trial_ended", MailLocale::EnUs) => (
            format!("Your ma3 team trial has ended — {org}"),
            format!(
                "The ma3 team trial for {org} ended on {date}; the organization is now {state}. Records are not deleted and stay searchable and exportable. Subscribe to restore writes: {link}"
            ),
        ),
        ("payment_failed", MailLocale::ZhCn) => (
            format!("ma3 付款失败 — {org}"),
            format!(
                "{org} 最近一次付款未能完成，当前状态：{state}。请更新付款方式，以免服务在 {date} 后中断：{link}"
            ),
        ),
        ("payment_failed", MailLocale::EnUs) => (
            format!("ma3 payment failed — {org}"),
            format!(
                "The latest payment for {org} did not complete (current state: {state}). Update the payment method before {date} to avoid interruption: {link}"
            ),
        ),
        ("read_only", MailLocale::ZhCn) => (
            format!("ma3 组织已进入只读 — {org}"),
            format!(
                "{org} 已于 {date} 进入{state}状态。组织空间仍可搜索和导出，但写入与确认将被拒绝。恢复订阅：{link}"
            ),
        ),
        ("read_only", MailLocale::EnUs) => (
            format!("Your ma3 organization is read-only — {org}"),
            format!(
                "{org} became {state} on {date}. The organization stays searchable and exportable, but writes and confirmations are rejected. Restore billing: {link}"
            ),
        ),
        ("read_only_90d", MailLocale::ZhCn) => (
            format!("ma3 组织只读已满 90 天 — {org}"),
            format!(
                "{org} 自 {date} 起处于{state}状态已满 90 天。记录不会被删除；你仍可导出全部内容。需要继续使用时请恢复订阅：{link}"
            ),
        ),
        ("read_only_90d", MailLocale::EnUs) => (
            format!("Your ma3 organization has been read-only for 90 days — {org}"),
            format!(
                "{org} has been {state} since {date} for 90 days. Nothing is deleted; you can still export everything. Restore billing to continue: {link}"
            ),
        ),
        ("prepaid_expiring_7d", MailLocale::ZhCn) => (
            format!("ma3 预付周期将在 7 天内到期 — {org}"),
            format!(
                "{org} 的预付周期将于 {date} 到期（当前状态：{state}）。到期后有 7 天宽限期，请及时续费：{link}"
            ),
        ),
        ("prepaid_expiring_7d", MailLocale::EnUs) => (
            format!("Your ma3 prepaid term ends within 7 days — {org}"),
            format!(
                "The prepaid term for {org} ends on {date} (current state: {state}). A 7-day grace period follows; renew in time: {link}"
            ),
        ),
        ("prepaid_expiring_1d", MailLocale::ZhCn) => (
            format!("ma3 预付周期将在 1 天内到期 — {org}"),
            format!(
                "{org} 的预付周期将于 {date} 到期（当前状态：{state}）。请立即续费以免进入只读：{link}"
            ),
        ),
        ("prepaid_expiring_1d", MailLocale::EnUs) => (
            format!("Your ma3 prepaid term ends within 1 day — {org}"),
            format!(
                "The prepaid term for {org} ends on {date} (current state: {state}). Renew now to avoid read-only: {link}"
            ),
        ),
        ("seats_changed", MailLocale::ZhCn) => (
            format!("ma3 席位已更新 — {org}"),
            format!(
                "{org} 的付费席位已根据成员数量更新为 {} 个（当前状态：{state}）。查看账单：{link}",
                ctx.seats.unwrap_or(0)
            ),
        ),
        ("seats_changed", MailLocale::EnUs) => (
            format!("Your ma3 seats changed — {org}"),
            format!(
                "{org} now has {} paid seat(s) to match its members (current state: {state}). View billing: {link}",
                ctx.seats.unwrap_or(0)
            ),
        ),
        (_, _) => return None,
    };
    let html = html_body(locale, &subject, &text, link);
    Some(RenderedMail {
        subject,
        text,
        html,
    })
}

fn feedback_status_label(locale: MailLocale, status: &str) -> &'static str {
    match (locale, status) {
        (MailLocale::ZhCn, "done") => "已完成",
        (MailLocale::ZhCn, "declined") => "不做",
        (MailLocale::ZhCn, _) => "已更新",
        (MailLocale::EnUs, "done") => "done",
        (MailLocale::EnUs, "declined") => "declined",
        (MailLocale::EnUs, _) => "updated",
    }
}

fn excerpt(text: &str, max: usize) -> String {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= max {
        return normalized;
    }
    let mut out: String = normalized.chars().take(max).collect();
    out.push('…');
    out
}

/// Render the user-level notification sent when feedback is resolved.
pub fn render_feedback_notification(
    locale: MailLocale,
    status: &str,
    admin_note: Option<&str>,
    message: &str,
    url: &str,
) -> RenderedMail {
    let status_label = feedback_status_label(locale, status);
    let note = admin_note
        .map(str::trim)
        .filter(|note| !note.is_empty())
        .unwrap_or(match locale {
            MailLocale::ZhCn => "（无回复）",
            MailLocale::EnUs => "(no reply)",
        });
    let excerpt = excerpt(message, 240);
    let (subject, text, cta) = match locale {
        MailLocale::ZhCn => (
            "你的 ma3 反馈已处理".to_owned(),
            format!(
                "你的 ma3 反馈已处理。\n\n状态：{status_label}\n回复：{note}\n原始内容：{excerpt}\n\n查看：{url}"
            ),
            "查看我的反馈",
        ),
        MailLocale::EnUs => (
            "Your ma3 feedback was handled".to_owned(),
            format!(
                "Your ma3 feedback was handled.\n\nStatus: {status_label}\nReply: {note}\nOriginal message: {excerpt}\n\nView: {url}"
            ),
            "View my feedback",
        ),
    };
    let html = format!(
        "<!doctype html><html><body><h2>{}</h2><p>{}</p><p><a href=\"{}\">{}</a></p></body></html>",
        escape_html(&subject),
        escape_html(&text),
        escape_html(url),
        cta
    );
    RenderedMail {
        subject,
        text,
        html,
    }
}

/// Handle a `notify_feedback` job: send one resolution e-mail to the submitter.
pub async fn notify_feedback(ctx: &AppCtx, job: &Job) -> anyhow::Result<()> {
    let Some(feedback_id) = payload_str(&job.payload, "feedback_id") else {
        anyhow::bail!("notify_feedback job has no feedback_id");
    };
    let Some(status) = payload_str(&job.payload, "status") else {
        anyhow::bail!("notify_feedback job has no status");
    };
    if !matches!(status, "done" | "declined") {
        return Ok(());
    }
    let Some(feedback) = ma3_store::repo::feedback::get(&ctx.pool, feedback_id).await? else {
        return Ok(());
    };
    let Some(user) = ma3_store::repo::users::find_by_id(&ctx.pool, &feedback.user_id).await? else {
        return Ok(());
    };
    let Some(email) = user.email.filter(|email| !email.trim().is_empty()) else {
        tracing::info!(
            feedback_id,
            "notify_feedback: submitter has no verified e-mail"
        );
        return Ok(());
    };
    let url = format!(
        "{}/feedback",
        ctx.config.public_base_url.as_str().trim_end_matches('/')
    );
    let locale = MailLocale::parse(Some(&user.locale));
    let rendered = render_feedback_notification(
        locale,
        status,
        feedback.admin_note.as_deref(),
        &feedback.message,
        &url,
    );
    match ctx
        .mailer
        .send(Email {
            to: vec![email],
            subject: rendered.subject,
            text: rendered.text,
            html: Some(rendered.html),
        })
        .await
    {
        Ok(()) => Ok(()),
        Err(error) => {
            if error
                .downcast_ref::<MailError>()
                .is_some_and(MailError::retryable)
            {
                Err(error)
            } else {
                tracing::error!(
                    feedback_id,
                    error = %error,
                    "feedback notification permanently rejected; not retrying"
                );
                Ok(())
            }
        }
    }
}

fn payload_str<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload.get(key).and_then(Value::as_str)
}

/// Handle a `notify` job.
///
/// Loads the org and owner contacts, renders one message per owner locale, and
/// sends through [`AppCtx::mailer`]. Users without an email are counted and
/// logged, never retried.
pub async fn notify(ctx: &AppCtx, job: &Job) -> anyhow::Result<()> {
    let Some(org_id) = payload_str(&job.payload, "org_id") else {
        anyhow::bail!("notify job has no org_id");
    };
    let Some(template) = payload_str(&job.payload, "template") else {
        anyhow::bail!("notify job has no template");
    };

    let org = billing::org_row(&ctx.pool, org_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("notify job references a missing org"))?;
    let sub = billing::subscription_row(&ctx.pool, org_id).await?;
    let state = billing::org_state_for(&org, sub.as_ref(), ctx.clock.now())
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let date = payload_str(&job.payload, "date")
        .map(ToOwned::to_owned)
        .or_else(|| {
            sub.as_ref()
                .and_then(|row| row.current_period_end)
                .map(|end| end.format("%Y-%m-%d").to_string())
        })
        .or_else(|| {
            org.trial_ends_at
                .map(|end| end.format("%Y-%m-%d").to_string())
        })
        .unwrap_or_else(|| ctx.clock.now().format("%Y-%m-%d").to_string());
    let seats = job
        .payload
        .get("seats")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok());

    let contacts = billing::org_owner_contacts(&ctx.pool, org_id).await?;
    let recipients: Vec<_> = contacts
        .iter()
        .filter(|contact| {
            contact
                .email
                .as_deref()
                .is_some_and(|email| !email.is_empty())
        })
        .collect();
    let skipped = contacts.len() - recipients.len();
    if skipped > 0 {
        tracing::info!(
            org_id,
            template,
            skipped,
            "notify: skipped organization owners without an email"
        );
    }
    if recipients.is_empty() {
        tracing::info!(
            org_id,
            template,
            "notify: no organization owner has an email; nothing sent"
        );
        return Ok(());
    }

    let locale = MailLocale::parse(recipients[0].locale.as_deref());
    let context = MailContext::new(
        ctx.config.public_base_url.as_str(),
        &org.name,
        &org.slug,
        state,
        &date,
        seats,
    );
    let Some(rendered) = render(template, locale, &context) else {
        anyhow::bail!("unknown notification template: {template}");
    };

    let email = Email {
        to: recipients
            .iter()
            .filter_map(|contact| contact.email.clone())
            .collect(),
        subject: rendered.subject,
        text: rendered.text,
        html: Some(rendered.html),
    };

    match ctx.mailer.send(email).await {
        Ok(()) => {
            tracing::info!(
                org_id,
                template,
                recipients = recipients.len(),
                "notification sent"
            );
            Ok(())
        }
        Err(error) => {
            if error
                .downcast_ref::<MailError>()
                .is_some_and(MailError::retryable)
            {
                Err(error)
            } else {
                tracing::error!(
                    org_id,
                    template,
                    error = %error,
                    "notification permanently rejected; not retrying"
                );
                Ok(())
            }
        }
    }
}

/// Deterministic dedupe suffix for a notification (the relevant date).
pub fn notification_suffix(date: &str) -> String {
    date.to_owned()
}

/// New notification job id helper (keeps `notify` payload shape in one place).
pub fn notification_payload(org_id: &str, template: &str, date: &str) -> Value {
    serde_json::json!({"org_id": org_id, "template": template, "date": date})
}

/// Prefix for notification dedupe keys (exposed for tests and jobs).
pub fn notification_dedupe_key(org_id: &str, template: &str, suffix: &str) -> String {
    format!("notify:{org_id}:{template}:{suffix}")
}
