//! Immutable Commons reports, run comparison and the diagnostic issue queue.

use std::collections::HashSet;

use ma3_core::model::SpaceKind;
use ma3_core::secrets;
use ma3_core::validate::FieldError;
use ma3_store::repo::{feedback, records, search_lab_cases, search_lab_reports};
use serde_json::json;
use sqlx::PgConnection;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};
use crate::eval::{self, EvalComparison, EvalOptions, EvalReport, EvalRunReport};
use crate::ids;
use crate::knowledge::RetrievalConfig;

pub use ma3_store::repo::search_lab_reports::{IssueRow, ReportRow};

use super::orgs::require_admin;

const MAX_REPORT_HISTORY: i64 = 50;
const MAX_ISSUES: i64 = 100;
const MAX_TITLE_CHARS: usize = 300;
const MAX_DIAGNOSIS_CHARS: usize = 4_000;
const MAX_CHANGE_REFERENCE_CHARS: usize = 2_000;
const MAX_EVIDENCE_CHARS: usize = 4_000;
const MAX_LINKED_CASES: usize = 20;

/// Issue categories allowed by the queue.
pub const ISSUE_CATEGORIES: &[&str] = &[
    "scope",
    "knowledge_gap",
    "missed_recall",
    "false_recall",
    "ranking",
    "service",
];

/// Issue statuses allowed by the queue.
pub const ISSUE_STATUSES: &[&str] = &["open", "diagnosing", "in_progress", "resolved", "declined"];

/// A stored report plus its decoded server-generated envelope.
#[derive(Debug, Clone)]
pub struct StoredReport {
    pub row: search_lab_reports::ReportRow,
    pub run: EvalRunReport,
}

/// Persist one server-generated Commons report. The caller never supplies the
/// JSON body or ids.
pub async fn persist_report(
    ctx: &AppCtx,
    actor: &RequestActor,
    run: &EvalRunReport,
    role: &str,
    baseline_id: Option<&str>,
) -> AppResult<String> {
    require_admin(ctx, actor)?;
    if !matches!(role, "baseline" | "candidate" | "run") {
        return Err(AppError::Validation(vec![FieldError::new(
            "role",
            "is not an allowed report role",
        )]));
    }
    let id = ids::new_id("labrep_");
    let report = serde_json::to_value(run).map_err(|error| AppError::Internal(error.into()))?;
    let retrieval =
        serde_json::to_value(run.retrieval).map_err(|error| AppError::Internal(error.into()))?;
    let inputs = serde_json::to_value(&run.input_fingerprints)
        .map_err(|error| AppError::Internal(error.into()))?;
    let metrics = json!({
        "mean_ndcg5": run.report.mean_ndcg5,
        "hit_rate": run.report.hit_rate,
        "top5_coverage": run.report.top5_coverage,
        "no_match_false_return_rate": run.report.no_match_false_return_rate,
        "positive_cases": run.report.positive_cases,
        "no_match_cases": run.report.no_match_cases,
        "pending_cases": run.report.pending_cases,
        "needs_review_cases": run.report.needs_review_cases,
    });
    let dimensions = run
        .embedder
        .dimensions
        .map(i32::try_from)
        .transpose()
        .map_err(|_| {
            AppError::Validation(vec![FieldError::new(
                "embedder_dimensions",
                "is too large to store",
            )])
        })?;
    search_lab_reports::insert(
        &ctx.pool,
        &search_lab_reports::NewReport {
            id: &id,
            format_version: i32::try_from(run.format_version).unwrap_or(i32::MAX),
            created_at: run.generated_at,
            created_by: actor.user_id(),
            code_version: &run.code_version,
            embedder_model: run.embedder.model.as_deref(),
            embedder_dimensions: dimensions,
            retrieval_config: &retrieval,
            dataset_fingerprint: &run.dataset_fingerprint,
            corpus_fingerprint: &run.corpus_fingerprint,
            input_fingerprints: &inputs,
            stable: run.stable,
            complete: run.complete,
            degraded: run.degraded,
            metrics: &metrics,
            report: &report,
            baseline_report_id: baseline_id,
            role,
        },
    )
    .await?;
    Ok(id)
}

/// Load a report by id, decoding only server-stored JSON.
pub async fn stored_report(
    ctx: &AppCtx,
    actor: &RequestActor,
    id: &str,
) -> AppResult<StoredReport> {
    require_admin(ctx, actor)?;
    let row = search_lab_reports::find(&ctx.pool, id)
        .await?
        .ok_or(AppError::NotFound)?;
    let run = serde_json::from_value::<EvalRunReport>(row.report.clone()).map_err(|error| {
        AppError::Validation(vec![FieldError::new(
            "report",
            format!("stored report cannot be decoded: {error}; rebuild the baseline"),
        )])
    })?;
    Ok(StoredReport { row, run })
}

/// Current published-Commons membership for report display redaction.
pub async fn public_record_ids(
    ctx: &AppCtx,
    actor: &RequestActor,
    ids: &[String],
) -> AppResult<HashSet<String>> {
    require_admin(ctx, actor)?;
    Ok(search_lab_reports::public_commons_ids(&ctx.pool, ids)
        .await?
        .into_iter()
        .collect())
}

/// Recent immutable reports.
pub async fn recent_reports(
    ctx: &AppCtx,
    actor: &RequestActor,
) -> AppResult<Vec<search_lab_reports::ReportRow>> {
    require_admin(ctx, actor)?;
    Ok(search_lab_reports::recent(&ctx.pool, MAX_REPORT_HISTORY).await?)
}

/// Compare two stored reports. Both are re-read from the database; a posted id
/// is only a lookup key, never trusted content.
pub async fn compare_stored_reports(
    ctx: &AppCtx,
    actor: &RequestActor,
    current_id: &str,
    baseline_id: &str,
    max_drop: f64,
) -> AppResult<EvalComparison> {
    require_admin(ctx, actor)?;
    if !max_drop.is_finite() || !(0.0..=1.0).contains(&max_drop) {
        return Err(AppError::Validation(vec![FieldError::new(
            "max_drop",
            "must be a finite value between 0 and 1",
        )]));
    }
    let current = stored_report(ctx, actor, current_id).await?;
    let baseline = stored_report(ctx, actor, baseline_id).await?;
    Ok(eval::compare_runs(
        &current.run,
        &baseline.run,
        EvalOptions { max_drop },
    ))
}

/// Run the current and candidate settings on the same frozen Commons set,
/// persist both immutable reports, and return `(baseline_id, candidate_id)`.
pub async fn run_commons_experiment(
    ctx: &AppCtx,
    actor: &RequestActor,
    candidate: RetrievalConfig,
) -> AppResult<(String, String)> {
    require_admin(ctx, actor)?;
    candidate.validate().map_err(AppError::Validation)?;
    let (baseline, candidate_run) = eval::run_pair_experiment(ctx, candidate).await?;
    let baseline_id = persist_report(ctx, actor, &baseline, "baseline", None).await?;
    let candidate_id =
        persist_report(ctx, actor, &candidate_run, "candidate", Some(&baseline_id)).await?;
    Ok((baseline_id, candidate_id))
}

/// Current dataset fingerprint, used to reject stale verification reports.
pub async fn current_dataset_fingerprint(ctx: &AppCtx) -> AppResult<String> {
    search_lab_cases::refresh_staleness(&ctx.pool).await?;
    let cases = search_lab_cases::all(&ctx.pool, i64::MAX).await?;
    let labels = search_lab_cases::all_labels(&ctx.pool).await?;
    Ok(eval::dataset_fingerprint(&cases, &labels))
}

/// Explicit input for creating or updating an issue.
#[derive(Debug, Clone, Default)]
pub struct IssueInput {
    pub category: String,
    pub status: String,
    pub title: String,
    pub diagnosis: String,
    pub case_ids: Vec<String>,
    pub change_reference: String,
    pub verification_report_id: Option<String>,
    pub replacement_record_id: Option<String>,
    pub verification_evidence: String,
    pub feedback_id: Option<String>,
    pub source: String,
}

/// One issue with linked case definitions for display.
#[derive(Debug, Clone)]
pub struct IssueView {
    pub row: search_lab_reports::IssueRow,
    pub cases: Vec<search_lab_reports::IssueCaseRow>,
}

fn validate_issue_text(
    field: &str,
    value: &str,
    max_chars: usize,
    required: bool,
) -> AppResult<String> {
    let value = value.trim().to_owned();
    if required && value.is_empty() {
        return Err(AppError::Validation(vec![FieldError::new(
            field,
            "must not be empty",
        )]));
    }
    if value.chars().count() > max_chars {
        return Err(AppError::Validation(vec![FieldError::new(
            field,
            format!("must be at most {max_chars} characters"),
        )]));
    }
    let findings = secrets::scan(&value);
    if !findings.is_empty() {
        return Err(AppError::SecretDetected(
            findings
                .into_iter()
                .map(|finding| secrets::FieldFinding {
                    field_path: field.to_owned(),
                    category: finding.category,
                })
                .collect(),
        ));
    }
    Ok(value)
}

fn validate_reference(field: &str, value: Option<&str>, max_chars: usize) -> AppResult<()> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    if value.chars().count() > max_chars {
        return Err(AppError::Validation(vec![FieldError::new(
            field,
            format!("must be at most {max_chars} characters"),
        )]));
    }
    let findings = secrets::scan(value);
    if !findings.is_empty() {
        return Err(AppError::SecretDetected(
            findings
                .into_iter()
                .map(|finding| secrets::FieldFinding {
                    field_path: field.to_owned(),
                    category: finding.category,
                })
                .collect(),
        ));
    }
    Ok(())
}

fn validate_references(input: &IssueInput) -> AppResult<()> {
    validate_reference(
        "verification_report_id",
        input.verification_report_id.as_deref(),
        128,
    )?;
    validate_reference(
        "replacement_record_id",
        input.replacement_record_id.as_deref(),
        64,
    )?;
    validate_reference("feedback_id", input.feedback_id.as_deref(), 128)?;
    for case_id in &input.case_ids {
        validate_reference("case_ids", Some(case_id), 128)?;
    }
    Ok(())
}

fn algorithm_category(category: &str) -> bool {
    matches!(category, "missed_recall" | "false_recall" | "ranking")
}

fn report_case<'a>(report: &'a EvalReport, case_id: &str) -> Option<&'a eval::EvalQueryScore> {
    report.queries.iter().find(|score| score.case_id == case_id)
}

fn case_definition_matches(score: &eval::EvalQueryScore, case: &search_lab_cases::CaseRow) -> bool {
    let expected_product = (!case.target_product.is_empty()).then(|| case.target_product.clone());
    score.query == case.query
        && score.expectation == case.expectation
        && score.critical == case.critical
        && score.tags == case.tags
        && score.target_product == expected_product
        && score.limit == case.result_limit.clamp(1, 20) as u32
}

/// Category-specific closure policy for an algorithm issue.
///
/// * no-match cases must return nothing;
/// * recall issues need a top-5 hit;
/// * false-recall issues need a useful hit and no known grade 0/1 result in
///   the complete top five;
/// * ranking issues need nDCG@5 = 1 over the declared labels.
fn case_category_failure(score: &eval::EvalQueryScore, category: &str) -> Option<String> {
    if score.expectation == "no_match" {
        return (score.no_match_false_return != Some(false))
            .then(|| "no-match case returned results".to_owned());
    }
    match category {
        "missed_recall" => (score.hit != Some(true)).then(|| "case did not hit@5".to_owned()),
        "false_recall" => {
            if score.hit != Some(true) {
                return Some("case did not hit@5".to_owned());
            }
            if score.displayed_top5 > 0
                && !score
                    .coverage
                    .is_some_and(|coverage| coverage >= 1.0 - 1e-9)
            {
                return Some("top-5 judgment coverage is incomplete".to_owned());
            }
            score
                .results
                .iter()
                .take(5)
                .find(|result| matches!(result.relevance, Some(0 | 1)))
                .map(|result| {
                    format!(
                        "known irrelevant result {} ranks #{} in the top five",
                        result.record_id, result.rank
                    )
                })
        }
        "ranking" => {
            if score.ndcg5.is_some_and(|value| value >= 1.0 - 1e-9) {
                None
            } else {
                Some("case nDCG@5 is below 1 over the declared labels".to_owned())
            }
        }
        _ => None,
    }
}

fn decode_report(row: &search_lab_reports::ReportRow) -> AppResult<EvalRunReport> {
    serde_json::from_value::<EvalRunReport>(row.report.clone()).map_err(|error| {
        AppError::Validation(vec![FieldError::new(
            "verification_report_id",
            format!("stored report cannot be decoded: {error}; run a new evaluation"),
        )])
    })
}

fn run_applicability_reasons(ctx: &AppCtx, run: &EvalRunReport) -> Vec<String> {
    let mut reasons = Vec::new();
    if run.retrieval != RetrievalConfig::default() {
        reasons.push(
            "the report used non-default experiment settings, not deployed behavior".to_owned(),
        );
    }
    if run.code_version != eval::current_code_version(ctx) {
        reasons.push("the report was produced by a different code version".to_owned());
    }
    if run.embedder != eval::embedder_metadata(ctx) {
        reasons.push("the report used a different embedding model or dimensionality".to_owned());
    }
    reasons
}

async fn lock_and_snapshot_cases(
    conn: &mut PgConnection,
    case_ids: &[String],
) -> AppResult<(Vec<search_lab_cases::CaseRow>, String, String)> {
    let mut ids = case_ids.to_vec();
    ids.sort();
    ids.dedup();
    let mut cases = Vec::with_capacity(ids.len());
    for id in &ids {
        let case = search_lab_cases::find_for_update(conn, id)
            .await?
            .ok_or(AppError::NotFound)?;
        cases.push(case);
    }
    let all = search_lab_cases::all_in_tx(conn, i64::MAX).await?;
    let labels = search_lab_cases::all_labels_in_tx(conn).await?;
    let dataset = eval::dataset_fingerprint(&all, &labels);
    let corpus = search_lab_reports::corpus_fingerprint_in_tx(conn).await?;
    Ok((cases, dataset, corpus))
}

async fn validate_algorithm_verification_in_tx(
    ctx: &AppCtx,
    conn: &mut PgConnection,
    input: &IssueInput,
    cases: &[search_lab_cases::CaseRow],
    dataset: &str,
    corpus: &str,
) -> AppResult<()> {
    if cases.is_empty() {
        return Err(AppError::Validation(vec![FieldError::new(
            "case_ids",
            "an algorithm issue needs at least one linked case",
        )]));
    }
    let Some(report_id) = input.verification_report_id.as_deref() else {
        return Err(AppError::Validation(vec![FieldError::new(
            "verification_report_id",
            "an algorithm issue needs a verification report",
        )]));
    };
    let row = search_lab_reports::find_in_tx(conn, report_id)
        .await?
        .ok_or(AppError::NotFound)?;
    let run = decode_report(&row)?;
    let mut reasons = eval::run_invalid_reasons(&run);
    reasons.extend(run_applicability_reasons(ctx, &run));
    if run.dataset_fingerprint != dataset {
        reasons.push(
            "the report does not match the current evaluation set; run a new evaluation".to_owned(),
        );
    }
    if run.corpus_fingerprint != corpus {
        reasons.push(
            "the report does not match the current corpus or ranking dependencies; run a new evaluation"
                .to_owned(),
        );
    }
    for case in cases {
        let Some(score) = report_case(&run.report, &case.id) else {
            reasons.push(format!("report does not contain case {}", case.id));
            continue;
        };
        if !case_definition_matches(score, case) {
            reasons.push(format!(
                "report case {} does not match the current sample definition",
                case.id
            ));
        }
        if let Some(failure) = case_category_failure(score, &input.category) {
            reasons.push(format!("case {}: {failure}", case.id));
        }
        if case.critical
            && let Some(failure) = case_category_failure(score, &input.category)
        {
            reasons.push(format!("critical case {}: {failure}", case.id));
        }
    }
    if reasons.is_empty() {
        Ok(())
    } else {
        Err(AppError::Validation(vec![FieldError::new(
            "verification_report_id",
            reasons.join("; "),
        )]))
    }
}

async fn validate_knowledge_gap_verification(
    ctx: &AppCtx,
    actor: &RequestActor,
    input: &IssueInput,
) -> AppResult<()> {
    let Some(replacement) = input.replacement_record_id.as_deref() else {
        return Err(AppError::Validation(vec![FieldError::new(
            "replacement_record_id",
            "a knowledge gap needs a published Commons replacement record",
        )]));
    };
    if input.verification_evidence.trim().is_empty() {
        return Err(AppError::Validation(vec![FieldError::new(
            "verification_evidence",
            "record how the replacement was verified",
        )]));
    }
    let record = records::get(&ctx.pool, replacement)
        .await?
        .ok_or(AppError::NotFound)?;
    let space = crate::spaces::space(ctx, actor, &record.space_id)
        .await
        .map_err(|_| AppError::NotFound)?;
    if record.status != "published" || space.ctx.kind != SpaceKind::Commons {
        return Err(AppError::Validation(vec![FieldError::new(
            "replacement_record_id",
            "must be a published Commons record",
        )]));
    }
    Ok(())
}

/// State checks that do not need case row locks.
async fn validate_non_algorithm_verification(
    ctx: &AppCtx,
    actor: &RequestActor,
    input: &IssueInput,
) -> AppResult<()> {
    if input.status != "resolved" || algorithm_category(&input.category) {
        return Ok(());
    }
    if input.category == "knowledge_gap" {
        validate_knowledge_gap_verification(ctx, actor, input).await
    } else if input.verification_evidence.trim().is_empty() {
        Err(AppError::Validation(vec![FieldError::new(
            "verification_evidence",
            "scope and service issues need explicit verification evidence",
        )]))
    } else {
        Ok(())
    }
}

/// Create one issue explicitly. Nothing is copied from private queries or
/// feedback text; `feedback_id` is only a reference.
pub async fn create_issue(
    ctx: &AppCtx,
    actor: &RequestActor,
    mut input: IssueInput,
) -> AppResult<IssueView> {
    require_admin(ctx, actor)?;
    input.category = input.category.trim().to_owned();
    input.status = input.status.trim().to_owned();
    input.source = input.source.trim().to_owned();
    if !ISSUE_CATEGORIES.contains(&input.category.as_str()) {
        return Err(AppError::Validation(vec![FieldError::new(
            "category",
            "is not an allowed issue category",
        )]));
    }
    if !ISSUE_STATUSES.contains(&input.status.as_str()) {
        return Err(AppError::Validation(vec![FieldError::new(
            "status",
            "is not an allowed issue status",
        )]));
    }
    if !matches!(
        input.source.as_str(),
        "manual" | "knowledge_gap" | "feedback"
    ) {
        return Err(AppError::Validation(vec![FieldError::new(
            "source",
            "is not an allowed issue source",
        )]));
    }
    input.title = validate_issue_text("title", &input.title, MAX_TITLE_CHARS, true)?;
    input.diagnosis =
        validate_issue_text("diagnosis", &input.diagnosis, MAX_DIAGNOSIS_CHARS, false)?;
    input.change_reference = validate_issue_text(
        "change_reference",
        &input.change_reference,
        MAX_CHANGE_REFERENCE_CHARS,
        false,
    )?;
    input.verification_evidence = validate_issue_text(
        "verification_evidence",
        &input.verification_evidence,
        MAX_EVIDENCE_CHARS,
        false,
    )?;
    input.case_ids.sort();
    input.case_ids.dedup();
    if input.case_ids.len() > MAX_LINKED_CASES {
        return Err(AppError::Validation(vec![FieldError::new(
            "case_ids",
            format!("must contain at most {MAX_LINKED_CASES} cases"),
        )]));
    }
    validate_references(&input)?;
    for case_id in &input.case_ids {
        if search_lab_cases::find(&ctx.pool, case_id).await?.is_none() {
            return Err(AppError::NotFound);
        }
    }
    if input.source == "feedback" && input.feedback_id.is_none() {
        return Err(AppError::Validation(vec![FieldError::new(
            "feedback_id",
            "a feedback-sourced issue needs a feedback reference",
        )]));
    }
    if let Some(feedback_id) = input.feedback_id.as_deref()
        && feedback::get(&ctx.pool, feedback_id).await?.is_none()
    {
        return Err(AppError::NotFound);
    }
    validate_non_algorithm_verification(ctx, actor, &input).await?;

    let id = ids::new_id("labissue_");
    let now = ctx.clock.now();
    let update = search_lab_reports::IssueUpdate {
        category: &input.category,
        status: &input.status,
        title: &input.title,
        diagnosis: &input.diagnosis,
        change_reference: &input.change_reference,
        verification_report_id: input.verification_report_id.as_deref(),
        replacement_record_id: input.replacement_record_id.as_deref(),
        verification_evidence: &input.verification_evidence,
        now,
    };
    let mut tx = ctx.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    if input.status == "resolved" && algorithm_category(&input.category) {
        let (cases, dataset, corpus) = lock_and_snapshot_cases(&mut tx, &input.case_ids).await?;
        validate_algorithm_verification_in_tx(ctx, &mut tx, &input, &cases, &dataset, &corpus)
            .await?;
    }
    let row = search_lab_reports::insert_issue_in_tx(
        &mut tx,
        &id,
        &update,
        input.feedback_id.as_deref(),
        &input.source,
        actor.user_id(),
    )
    .await?;
    search_lab_reports::replace_issue_cases_in_tx(&mut tx, &row.id, &input.case_ids).await?;
    ma3_store::repo::orgs::audit_in_tx(
        &mut tx,
        actor.user_id(),
        "search_lab.issue_create",
        &row.id,
        &json!({
            "category": row.category,
            "status": row.status,
            "source": row.source,
            "case_ids": input.case_ids,
        }),
        now,
    )
    .await?;
    tx.commit().await?;
    issue_by_id(ctx, actor, &row.id)
        .await?
        .ok_or(AppError::NotFound)
}

/// Update an issue. A resolved status is re-validated on every save so stale
/// evidence cannot be kept while the category changes.
pub async fn update_issue(
    ctx: &AppCtx,
    actor: &RequestActor,
    issue_id: &str,
    mut input: IssueInput,
) -> AppResult<IssueView> {
    require_admin(ctx, actor)?;
    validate_reference("issue_id", Some(issue_id), 128)?;
    input.category = input.category.trim().to_owned();
    input.status = input.status.trim().to_owned();
    if !ISSUE_CATEGORIES.contains(&input.category.as_str()) {
        return Err(AppError::Validation(vec![FieldError::new(
            "category",
            "is not an allowed issue category",
        )]));
    }
    if !ISSUE_STATUSES.contains(&input.status.as_str()) {
        return Err(AppError::Validation(vec![FieldError::new(
            "status",
            "is not an allowed issue status",
        )]));
    }
    input.title = validate_issue_text("title", &input.title, MAX_TITLE_CHARS, true)?;
    input.diagnosis =
        validate_issue_text("diagnosis", &input.diagnosis, MAX_DIAGNOSIS_CHARS, false)?;
    input.change_reference = validate_issue_text(
        "change_reference",
        &input.change_reference,
        MAX_CHANGE_REFERENCE_CHARS,
        false,
    )?;
    input.verification_evidence = validate_issue_text(
        "verification_evidence",
        &input.verification_evidence,
        MAX_EVIDENCE_CHARS,
        false,
    )?;
    input.case_ids.sort();
    input.case_ids.dedup();
    if input.case_ids.len() > MAX_LINKED_CASES {
        return Err(AppError::Validation(vec![FieldError::new(
            "case_ids",
            format!("must contain at most {MAX_LINKED_CASES} cases"),
        )]));
    }
    validate_references(&input)?;
    for case_id in &input.case_ids {
        if search_lab_cases::find(&ctx.pool, case_id).await?.is_none() {
            return Err(AppError::NotFound);
        }
    }
    validate_non_algorithm_verification(ctx, actor, &input).await?;

    let now = ctx.clock.now();
    let update = search_lab_reports::IssueUpdate {
        category: &input.category,
        status: &input.status,
        title: &input.title,
        diagnosis: &input.diagnosis,
        change_reference: &input.change_reference,
        verification_report_id: input.verification_report_id.as_deref(),
        replacement_record_id: input.replacement_record_id.as_deref(),
        verification_evidence: &input.verification_evidence,
        now,
    };
    let mut tx = ctx.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    let current = search_lab_reports::find_issue_for_update(&mut tx, issue_id)
        .await?
        .ok_or(AppError::NotFound)?;
    // Re-check the category/status consistency after taking the row lock.
    if current.status == "resolved"
        && current.category != input.category
        && input.status == "resolved"
    {
        return Err(AppError::Validation(vec![FieldError::new(
            "category",
            "reset the status before changing the category of a resolved issue",
        )]));
    }
    if input.status == "resolved" && algorithm_category(&input.category) {
        let (cases, dataset, corpus) = lock_and_snapshot_cases(&mut tx, &input.case_ids).await?;
        validate_algorithm_verification_in_tx(ctx, &mut tx, &input, &cases, &dataset, &corpus)
            .await?;
    }
    let row = search_lab_reports::update_issue_in_tx(&mut tx, issue_id, &update)
        .await?
        .ok_or(AppError::NotFound)?;
    search_lab_reports::replace_issue_cases_in_tx(&mut tx, issue_id, &input.case_ids).await?;
    ma3_store::repo::orgs::audit_in_tx(
        &mut tx,
        actor.user_id(),
        "search_lab.issue_update",
        issue_id,
        &json!({
            "category": {"before": current.category, "after": row.category},
            "status": {"before": current.status, "after": row.status},
            "case_ids": input.case_ids,
        }),
        now,
    )
    .await?;
    tx.commit().await?;
    issue_by_id(ctx, actor, issue_id)
        .await?
        .ok_or(AppError::NotFound)
}

/// Recent issues with linked case definitions.
pub async fn recent_issues(ctx: &AppCtx, actor: &RequestActor) -> AppResult<Vec<IssueView>> {
    require_admin(ctx, actor)?;
    let rows = search_lab_reports::recent_issues(&ctx.pool, MAX_ISSUES).await?;
    let mut views = Vec::with_capacity(rows.len());
    for row in rows {
        let cases = search_lab_reports::issue_cases(&ctx.pool, &row.id).await?;
        views.push(IssueView { row, cases });
    }
    Ok(views)
}

/// Load one issue.
pub async fn issue_by_id(
    ctx: &AppCtx,
    actor: &RequestActor,
    issue_id: &str,
) -> AppResult<Option<IssueView>> {
    require_admin(ctx, actor)?;
    let Some(row) = search_lab_reports::find_issue(&ctx.pool, issue_id).await? else {
        return Ok(None);
    };
    let cases = search_lab_reports::issue_cases(&ctx.pool, &row.id).await?;
    Ok(Some(IssueView { row, cases }))
}

/// Verify that linked cases are unique and exist (used by web form parsing).
pub fn dedupe_case_ids(ids: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    ids.iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
        .filter(|id| seen.insert((*id).to_owned()))
        .map(ToOwned::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::{EvalQueryScore, EvalResultRow};

    fn score(results: &[(usize, i32)], ndcg: f64, hit: bool, coverage: f64) -> EvalQueryScore {
        EvalQueryScore {
            case_id: "case_test".to_owned(),
            query: "query".to_owned(),
            expectation: "match".to_owned(),
            critical: false,
            tags: Vec::new(),
            target_product: None,
            limit: 20,
            judgments: results.len(),
            ndcg5: Some(ndcg),
            hit: Some(hit),
            known_top5: results.len(),
            displayed_top5: results.len(),
            coverage: Some(coverage),
            no_match_false_return: None,
            results: results
                .iter()
                .map(|(rank, relevance)| EvalResultRow {
                    record_id: format!("vk_{rank}"),
                    rank: *rank,
                    relevance: Some(*relevance),
                })
                .collect(),
        }
    }

    #[test]
    fn closure_policy_is_category_specific() {
        let recall = score(&[(1, 3)], 1.0, true, 1.0);
        assert!(case_category_failure(&recall, "missed_recall").is_none());

        let false_recall = score(&[(1, 3), (2, 0)], 1.0, true, 1.0);
        assert!(case_category_failure(&false_recall, "false_recall").is_some());
        assert!(case_category_failure(&false_recall, "missed_recall").is_none());

        let ranking = score(&[(1, 1), (2, 3)], 0.75, true, 1.0);
        assert!(case_category_failure(&ranking, "ranking").is_some());
        assert!(case_category_failure(&ranking, "missed_recall").is_none());

        let no_match = EvalQueryScore {
            expectation: "no_match".to_owned(),
            ndcg5: None,
            hit: None,
            coverage: None,
            no_match_false_return: Some(true),
            results: vec![EvalResultRow {
                record_id: "vk_wrong".to_owned(),
                rank: 1,
                relevance: None,
            }],
            ..recall
        };
        assert!(case_category_failure(&no_match, "missed_recall").is_some());
    }
}
