//! Record page view model and rendering.

use askama::Template;
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use ma3_app::knowledge::{RecordPermissions, RecordView};
use ma3_core::model::{LinkKind, RecordStatus};

use super::base::{PageBase, format_time};

#[derive(Debug, Clone)]
struct StepItem {
    action: String,
    detail: String,
}

#[derive(Debug, Clone)]
struct EvidenceItem {
    kind: String,
    summary: String,
    reference: String,
}

#[derive(Debug, Clone)]
struct EnvItem {
    key: String,
    value: String,
}

#[derive(Debug, Clone)]
struct LinkItem {
    kind: String,
    id: String,
    title: String,
    deleted: bool,
}

#[derive(Debug, Clone)]
struct RecentItem {
    user: String,
    verdict_code: String,
    verdict: String,
    note: String,
    at: String,
}

#[derive(Debug, Clone)]
struct RecordItem {
    id: String,
    title: String,
    author: String,
    space: String,
    status_code: String,
    status_label: String,
    outcome_code: String,
    outcome_label: String,
    notice: String,
    hidden_reason: String,
    summary: String,
    applicable_if: Vec<String>,
    not_applicable_if: Vec<String>,
    steps: Vec<StepItem>,
    evidence: Vec<EvidenceItem>,
    recent: Vec<RecentItem>,
    tags: Vec<String>,
    target: String,
    environment: Vec<EnvItem>,
    links_out: Vec<LinkItem>,
    links_in: Vec<LinkItem>,
    confirm: i64,
    refute: i64,
    total: i64,
    has_mine: bool,
    mine_verdict: String,
    mine_note: String,
    created: String,
    updated: String,
    published: String,
    publish_at: String,
    applicable_text: String,
    not_applicable_text: String,
    tags_text: String,
}

#[derive(Template)]
#[template(path = "record.html")]
struct RecordPage {
    base: PageBase,
    record: RecordItem,
    is_author: bool,
    can_attest: bool,
    can_flag: bool,
    can_delete: bool,
    can_hide: bool,
    can_share: bool,
    can_publish: bool,
    can_edit: bool,
    search_id: String,
    error: String,
}

fn link_kind(base: &PageBase, kind: LinkKind) -> String {
    let key = match kind {
        LinkKind::DerivedFrom => "record.link.derived_from",
        LinkKind::Supersedes => "record.link.supersedes",
    };
    base.t.t(key).to_owned()
}

fn record_item(base: &PageBase, view: RecordView) -> RecordItem {
    let status_code = view.status.as_str().to_owned();
    let status_label = base.t.t(&format!("record.status.{status_code}")).to_owned();
    let outcome_code = view.outcome.as_str().to_owned();
    let outcome_label = base
        .t
        .t(&format!("record.outcome.{outcome_code}"))
        .to_owned();
    let notice = match view.status {
        RecordStatus::Pending => base.t.t("record.pending_notice"),
        RecordStatus::Published => base.t.t("record.published_notice"),
        RecordStatus::Hidden => base.t.t("record.hidden_notice"),
    }
    .to_owned();

    let links_out = view
        .links_out
        .into_iter()
        .map(|link| {
            let deleted = link.title.is_none();
            LinkItem {
                kind: link_kind(base, link.kind),
                id: link.target_id,
                title: link.title.unwrap_or_default(),
                deleted,
            }
        })
        .collect();
    let links_in = view
        .links_in
        .into_iter()
        .map(|link| LinkItem {
            kind: link_kind(base, link.kind),
            id: link.source_id,
            title: link.title,
            deleted: false,
        })
        .collect();

    let recent = view
        .attestations
        .recent
        .into_iter()
        .map(|item| RecentItem {
            user: item.user,
            verdict_code: item.verdict.as_str().to_owned(),
            verdict: base
                .t
                .t(&format!("record.{}", item.verdict.as_str()))
                .to_owned(),
            note: item.note.unwrap_or_default(),
            at: format_time(Some(item.at), ""),
        })
        .collect::<Vec<_>>();

    let (has_mine, mine_verdict, mine_note) = match view.mine {
        Some(mine) => (
            true,
            base.t
                .t(&format!("record.{}", mine.verdict.as_str()))
                .to_owned(),
            mine.note.unwrap_or_default(),
        ),
        None => (false, String::new(), String::new()),
    };

    RecordItem {
        id: view.id,
        title: view.title,
        author: view.author,
        space: view.space.name,
        status_code,
        status_label,
        outcome_code,
        outcome_label,
        notice,
        hidden_reason: view.hidden_reason.unwrap_or_default(),
        summary: view.summary,
        applicable_text: view.applicable_if.join("\n"),
        not_applicable_text: view.not_applicable_if.join("\n"),
        tags_text: view.tags.join(", "),
        applicable_if: view.applicable_if,
        not_applicable_if: view.not_applicable_if,
        tags: view.tags,
        steps: view
            .steps
            .into_iter()
            .map(|step| StepItem {
                action: step.action,
                detail: step.detail.unwrap_or_default(),
            })
            .collect(),
        evidence: view
            .evidence
            .into_iter()
            .map(|item| EvidenceItem {
                kind: base
                    .t
                    .t(&format!("record.evidence_kind.{}", item.kind.as_str())),
                summary: item.summary,
                reference: item.reference.unwrap_or_default(),
            })
            .collect(),
        target: view
            .target
            .map(|target| match target.component {
                Some(component) if !component.is_empty() => {
                    format!("{} / {component}", target.product)
                }
                _ => target.product,
            })
            .unwrap_or_default(),
        environment: view
            .environment
            .as_object()
            .map(|map| {
                map.iter()
                    .map(|(key, value)| EnvItem {
                        key: key.clone(),
                        value: match value {
                            serde_json::Value::String(text) => text.clone(),
                            other => other.to_string(),
                        },
                    })
                    .collect()
            })
            .unwrap_or_default(),
        links_out,
        links_in,
        confirm: view.attestations.confirm,
        refute: view.attestations.refute,
        total: view.attestations.confirm + view.attestations.refute,
        has_mine,
        mine_verdict,
        mine_note,
        created: format_time(Some(view.created_at), ""),
        updated: format_time(Some(view.updated_at), ""),
        published: format_time(view.published_at, ""),
        publish_at: format_time(view.publish_at, ""),
        recent,
    }
}

pub(super) fn render_record(
    base: PageBase,
    view: RecordView,
    perms: RecordPermissions,
    search_id: &str,
    error: String,
    status: StatusCode,
) -> Response {
    let is_author = perms.is_author;
    let can_attest = perms.can_attest && view.status == RecordStatus::Published;
    let can_flag = perms.can_flag;
    let can_delete = perms.can_delete;
    let can_hide = perms.can_hide;
    let can_publish = perms.can_publish;
    let can_edit = perms.can_edit;
    let can_share = perms.can_share;
    let record = record_item(&base, view);
    let template = RecordPage {
        base,
        record,
        is_author,
        can_attest,
        can_flag,
        can_delete,
        can_hide,
        can_share,
        can_publish,
        can_edit,
        search_id: search_id.to_owned(),
        error,
    };
    match template.render() {
        Ok(html) => (status, Html(html)).into_response(),
        Err(render_error) => {
            tracing::error!(error = %render_error, "record template render failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "template error").into_response()
        }
    }
}
