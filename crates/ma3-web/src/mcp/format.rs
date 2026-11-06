//! Compact LLM-readable text for each tool result (architecture §6.2).

use ma3_app::feedback::FeedbackResult;
use ma3_app::knowledge::{AttestResult, ManageResult, RecordView, SearchResponse, WriteResult};
use ma3_core::model::RecordStatus;

/// Collapse newlines so simple results stay one line.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// `[n] id · space · outcome · ✔c ✘r[ · superseded-by …]` plus title/summary.
pub fn search(response: &SearchResponse) -> String {
    if response.results.is_empty() {
        return format!(
            "No matching records. If you solve this task, consider ma3_write.\nsearch_id: {}",
            response.search_id
        );
    }
    let mut blocks = Vec::with_capacity(response.results.len());
    for (index, hit) in response.results.iter().enumerate() {
        let mut header = format!(
            "[{}] {} · {} · {} · {} · ✔{} ✘{}",
            index + 1,
            hit.id,
            hit.url,
            hit.space.name,
            hit.outcome.as_str(),
            hit.attestations.confirm,
            hit.attestations.refute
        );
        if matches!(hit.status, RecordStatus::Pending) {
            header.push_str(" (pending, visible only to you)");
        }
        if !hit.links.superseded_by.is_empty() {
            header.push_str(" · superseded-by ");
            header.push_str(&hit.links.superseded_by.join(", "));
        }
        blocks.push(format!(
            "{header}\n{}\n{}",
            hit.title,
            truncate(&hit.summary, 400)
        ));
    }
    let mut text = blocks.join("\n\n");
    if let Some(notice) = &response.notice {
        text.push_str("\n\nNotice: ");
        text.push_str(notice);
    }
    text.push_str(&format!("\nsearch_id: {}", response.search_id));
    text
}

/// Full record text for `ma3_get`.
pub fn record(view: &RecordView) -> String {
    let mut lines = vec![
        view.title.clone(),
        format!(
            "{} · {} · by @{} · {}",
            view.outcome.as_str(),
            view.space.name,
            view.author,
            view.status.as_str()
        ),
    ];
    if !view.applicable_if.is_empty() {
        lines.push(format!("Applies if: {}", view.applicable_if.join(" | ")));
    }
    if !view.not_applicable_if.is_empty() {
        lines.push(format!("Not if: {}", view.not_applicable_if.join(" | ")));
    }
    if !view.steps.is_empty() {
        lines.push("Steps:".to_owned());
        for (index, step) in view.steps.iter().enumerate() {
            match &step.detail {
                Some(detail) if !detail.trim().is_empty() => {
                    lines.push(format!("{}. {} — {}", index + 1, step.action, detail));
                }
                _ => lines.push(format!("{}. {}", index + 1, step.action)),
            }
        }
    }
    if !view.evidence.is_empty() {
        lines.push("Evidence:".to_owned());
        for evidence in &view.evidence {
            match &evidence.reference {
                Some(reference) if !reference.trim().is_empty() => lines.push(format!(
                    "- [{}] {} ({})",
                    evidence.kind.as_str(),
                    evidence.summary,
                    reference
                )),
                _ => lines.push(format!(
                    "- [{}] {}",
                    evidence.kind.as_str(),
                    evidence.summary
                )),
            }
        }
    }
    if !view.links_out.is_empty() || !view.links_in.is_empty() {
        lines.push("Links:".to_owned());
        for link in &view.links_out {
            lines.push(format!(
                "- {} → {} ({})",
                link.kind.as_str(),
                link.target_id,
                link.title.as_deref().unwrap_or("deleted record")
            ));
        }
        for link in &view.links_in {
            lines.push(format!(
                "- {} ← {} ({})",
                link.kind.as_str(),
                link.source_id,
                link.title
            ));
        }
    }
    lines.push(format!(
        "Attestations: ✔{} ✘{}",
        view.attestations.confirm, view.attestations.refute
    ));
    if let Some(mine) = &view.mine {
        lines.push(format!("Your verdict: {}", mine.verdict.as_str()));
    }
    if !view.tags.is_empty() {
        lines.push(format!("Tags: {}", view.tags.join(", ")));
    }
    lines.join("\n")
}

/// `Recorded …` text for `ma3_write`.
pub fn write(result: &WriteResult) -> String {
    let mut text = match &result.id {
        Some(id) => {
            let status = result
                .status
                .map(|status| status.as_str().to_owned())
                .unwrap_or_else(|| "unknown".to_owned());
            match result.publish_at {
                Some(publish_at) => format!(
                    "Recorded {id} in {} ({status}, publishes at {}).",
                    result.space.name,
                    publish_at.to_rfc3339()
                ),
                None => format!("Recorded {id} in {} ({status}).", result.space.name),
            }
        }
        None => "Dry run: nothing was recorded.".to_owned(),
    };
    if !result.warnings.is_empty() {
        text.push(' ');
        text.push_str(&result.warnings.join(" "));
    }
    if !result.similar.is_empty() {
        let similar = result
            .similar
            .iter()
            .map(|item| format!("{} ({:.2})", item.id, item.similarity))
            .collect::<Vec<_>>()
            .join(", ");
        text.push_str(&format!("\nSimilar: {similar}"));
    }
    text
}

/// One-line text for `ma3_attest`.
pub fn attest(result: &AttestResult) -> String {
    let mut text = format!(
        "Attested {}: ✔{} ✘{}",
        result.record_id, result.attestations.confirm, result.attestations.refute
    );
    if let Some(mine) = result.mine {
        text.push_str(&format!("; your verdict: {}", mine.as_str()));
    }
    if let Some(flag_id) = &result.flag_id {
        text.push_str(&format!("; flag {flag_id}"));
    }
    text
}

/// One-line text for `ma3_send_feedback`.
pub fn feedback(result: &FeedbackResult) -> String {
    format!(
        "Feedback {} recorded (status {}). {}",
        result.feedback_id, result.status, result.url
    )
}

/// One-line text for `ma3_manage`.
pub fn manage(result: &ManageResult) -> String {
    let mut text = format!("{} {}", result.action, result.record_id);
    if let Some(status) = &result.status {
        text.push_str(&format!(": {status}"));
    }
    if let Some(new_id) = &result.new_record_id {
        text.push_str(&format!("; created {new_id}"));
    }
    text
}
