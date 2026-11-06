//! Ranking inspection and evaluation labels (`/admin/search-lab`).
//!
//! Every search run here is forced to the Commons scope. Platform admins get no
//! access to private spaces, and the explain output never contains them.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use ma3_core::validate::FieldError;
use ma3_store::repo::{records, search_judgments, search_logs};
use serde_json::json;

use crate::actor::RequestActor;
use crate::context::AppCtx;
use crate::error::{AppError, AppResult};
use crate::ids;
use crate::knowledge::{self, Scope, SearchExplanation, SearchOptions, SearchParams};

use super::orgs::require_admin;

/// Implicit feedback signals for one record in the last 30 days.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SignalCounts {
    pub get: i64,
    pub confirm: i64,
    pub refute: i64,
}

/// A search-lab hit with its ranking breakdown.
#[derive(Debug, Clone)]
pub struct SearchLabHit {
    pub id: String,
    pub title: String,
    pub author: String,
    pub space: String,
    pub status: String,
    pub published_at: Option<DateTime<Utc>>,
    pub explanation: SearchExplanation,
    pub signals: SignalCounts,
}

/// One explained Commons-only search.
#[derive(Debug, Clone)]
pub struct SearchLabResult {
    pub query: String,
    pub notice: Option<String>,
    pub hits: Vec<SearchLabHit>,
}

/// One saved relevance label.
#[derive(Debug, Clone)]
pub struct JudgmentView {
    pub query: String,
    pub record_id: String,
    pub relevance: i32,
    pub updated_at: DateTime<Utc>,
}

/// nDCG@5 for one judged query.
#[derive(Debug, Clone)]
pub struct JudgedQueryScore {
    pub query: String,
    pub judgments: usize,
    pub ndcg5: f64,
}

/// Aggregated evaluation over every judged query.
#[derive(Debug, Clone, Default)]
pub struct SearchEvaluation {
    pub average_ndcg5: Option<f64>,
    pub queries: Vec<JudgedQueryScore>,
}

/// Recent Commons-only queries available for replay.
pub async fn recent_queries(ctx: &AppCtx, actor: &RequestActor) -> AppResult<Vec<String>> {
    require_admin(ctx, actor)?;
    Ok(search_logs::recent_commons(&ctx.pool, 20).await?)
}

/// Run one explained search limited to Commons.
pub async fn run(
    ctx: &AppCtx,
    actor: &RequestActor,
    query: &str,
    tags: &[String],
    limit: u32,
) -> AppResult<SearchLabResult> {
    require_admin(ctx, actor)?;
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::Validation(vec![FieldError::new(
            "query",
            "must not be empty",
        )]));
    }
    let params = SearchParams {
        query: query.to_owned(),
        scope: Scope::Commons,
        space: None,
        tags: tags.to_vec(),
        target_product: None,
        limit: limit.clamp(1, 20),
    };
    let outcome = knowledge::search_with_options(
        ctx,
        actor,
        params,
        SearchOptions {
            explain: true,
            record_log: false,
            consume_quota: false,
            ..SearchOptions::default()
        },
    )
    .await?;
    let explanations: HashMap<String, SearchExplanation> = outcome
        .explanations
        .into_iter()
        .map(|explanation| (explanation.record_id.clone(), explanation))
        .collect();
    let mut hits: Vec<SearchLabHit> = outcome
        .response
        .results
        .into_iter()
        .filter_map(|hit| {
            let explanation = explanations.get(&hit.id)?.clone();
            Some(SearchLabHit {
                id: hit.id,
                title: hit.title,
                author: hit.author,
                space: hit.space.name,
                status: hit.status.as_str().to_owned(),
                published_at: hit.published_at,
                explanation,
                signals: SignalCounts::default(),
            })
        })
        .collect();
    let ids: Vec<String> = hits.iter().map(|hit| hit.id.clone()).collect();
    let now = ctx.clock.now();
    let rows = ma3_store::repo::insights::record_signals(
        &ctx.pool,
        &ids,
        now - chrono::Duration::days(30),
        now,
    )
    .await?;
    let mut by_record: HashMap<String, SignalCounts> = HashMap::new();
    for row in rows {
        let signals = by_record.entry(row.record_id).or_default();
        match row.kind.as_str() {
            "get" => signals.get = row.count,
            "confirm" => signals.confirm = row.count,
            "refute" => signals.refute = row.count,
            _ => {}
        }
    }
    for hit in &mut hits {
        if let Some(signals) = by_record.get(&hit.id) {
            hit.signals = *signals;
        }
    }
    Ok(SearchLabResult {
        query: query.to_owned(),
        notice: outcome.response.notice,
        hits,
    })
}

/// Knowledge-gap queries to label next, newest search first.
pub async fn knowledge_gaps(
    ctx: &AppCtx,
    actor: &RequestActor,
    limit: i64,
) -> AppResult<Vec<crate::insights::Gap>> {
    require_admin(ctx, actor)?;
    let now = ctx.clock.now();
    crate::insights::knowledge_gaps(ctx, now - chrono::Duration::days(30), now, limit).await
}

/// Save or update one graded relevance label (0–3) for a Commons record.
pub async fn save_judgment(
    ctx: &AppCtx,
    actor: &RequestActor,
    query: &str,
    record_id: &str,
    relevance: i32,
) -> AppResult<()> {
    require_admin(ctx, actor)?;
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::Validation(vec![FieldError::new(
            "query",
            "must not be empty",
        )]));
    }
    if !(0..=3).contains(&relevance) {
        return Err(AppError::Validation(vec![FieldError::new(
            "relevance",
            "must be between 0 and 3",
        )]));
    }
    if !records::is_commons(&ctx.pool, record_id).await? {
        return Err(AppError::NotFound);
    }
    let now = ctx.clock.now();
    let before = search_judgments::find(&ctx.pool, query, record_id)
        .await?
        .map(|row| row.relevance);
    search_judgments::upsert(
        &ctx.pool,
        &ids::new_id("judg_"),
        query,
        record_id,
        relevance,
        actor.user_id(),
        now,
    )
    .await?;
    ma3_store::repo::orgs::audit(
        &ctx.pool,
        actor.user_id(),
        "search_judgment.save",
        record_id,
        &json!({
            "query": query,
            "before": {"relevance": before},
            "after": {"relevance": relevance},
        }),
        now,
    )
    .await?;
    Ok(())
}

/// Labels for one query, newest first.
pub async fn judgments(
    ctx: &AppCtx,
    actor: &RequestActor,
    query: &str,
) -> AppResult<Vec<JudgmentView>> {
    require_admin(ctx, actor)?;
    Ok(search_judgments::for_query(&ctx.pool, query)
        .await?
        .into_iter()
        .map(|row| JudgmentView {
            query: row.query,
            record_id: row.record_id,
            relevance: row.relevance,
            updated_at: row.updated_at,
        })
        .collect())
}

fn dcg(relevances: impl IntoIterator<Item = i32>) -> f64 {
    relevances
        .into_iter()
        .enumerate()
        .map(|(index, relevance)| {
            let gain = (2f64.powi(relevance) - 1.0).max(0.0);
            gain / ((index as f64 + 2.0).log2())
        })
        .sum()
}

fn ndcg_at_5(ranked_relevances: &[i32], all_judged: &[i32]) -> f64 {
    let mut ideal: Vec<i32> = all_judged.to_vec();
    ideal.sort_unstable_by(|left, right| right.cmp(left));
    let ideal = dcg(ideal.into_iter().take(5));
    if ideal <= 0.0 {
        return 0.0;
    }
    let actual = dcg(ranked_relevances.iter().take(5).copied());
    (actual / ideal).clamp(0.0, 1.0)
}

/// Compute nDCG@5 over every query that has at least one label.
pub async fn evaluation(ctx: &AppCtx, actor: &RequestActor) -> AppResult<SearchEvaluation> {
    require_admin(ctx, actor)?;
    let all = search_judgments::all(&ctx.pool).await?;
    let mut by_query: HashMap<String, Vec<search_judgments::JudgmentRow>> = HashMap::new();
    for row in all {
        by_query.entry(row.query.clone()).or_default().push(row);
    }
    let mut queries: Vec<String> = by_query.keys().cloned().collect();
    queries.sort();

    let mut scores = Vec::new();
    for query in queries {
        let rows = match by_query.get(&query) {
            Some(rows) => rows,
            None => continue,
        };
        let judged: HashMap<&str, i32> = rows
            .iter()
            .map(|row| (row.record_id.as_str(), row.relevance))
            .collect();
        let all_judged: Vec<i32> = rows.iter().map(|row| row.relevance).collect();
        let result = match run(ctx, actor, &query, &[], 20).await {
            Ok(result) => result,
            Err(AppError::Validation(_)) => continue,
            Err(error) => return Err(error),
        };
        let ranked: Vec<i32> = result
            .hits
            .iter()
            .map(|hit| judged.get(hit.id.as_str()).copied().unwrap_or(0))
            .collect();
        scores.push(JudgedQueryScore {
            query,
            judgments: rows.len(),
            ndcg5: ndcg_at_5(&ranked, &all_judged),
        });
    }

    let average = if scores.is_empty() {
        None
    } else {
        Some(scores.iter().map(|score| score.ndcg5).sum::<f64>() / scores.len() as f64)
    };
    Ok(SearchEvaluation {
        average_ndcg5: average,
        queries: scores,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ndcg_rewards_the_ideal_order() {
        assert!((ndcg_at_5(&[3, 2, 1], &[3, 2, 1]) - 1.0).abs() < 1e-12);
        assert!(ndcg_at_5(&[1, 2, 3], &[3, 2, 1]) < 1.0);
        assert_eq!(ndcg_at_5(&[0, 0], &[0, 0]), 0.0);
    }
}
