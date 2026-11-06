//! `ma3 eval`: retrieval quality on the judged query set (architecture §7.4).
//!
//! Every query runs through the production pipeline with Commons as the only
//! readable space. The synthetic system actor bypasses user rate limits, and the
//! search options disable query-log and usage-event writes.

use std::collections::HashMap;

use ma3_core::model::UserId;
use ma3_core::policy::Actor;
use serde::{Deserialize, Serialize};

use crate::actor::{Credential, RequestActor};
use crate::context::AppCtx;
use crate::error::AppResult;
use crate::knowledge::{self, Scope, SearchOptions, SearchParams};
use ma3_store::repo::search_judgments;

/// One judged query's score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalQueryScore {
    pub query: String,
    pub judgments: usize,
    pub ndcg5: f64,
    pub hit: bool,
}

/// Aggregate evaluation report (also the `--json` and baseline format).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct EvalReport {
    pub mean_ndcg5: Option<f64>,
    pub hit_rate: Option<f64>,
    pub queries: Vec<EvalQueryScore>,
}

/// Baseline comparison options.
#[derive(Debug, Clone, Copy)]
pub struct EvalOptions {
    pub max_drop: f64,
}

/// A metric that fell below the baseline by more than the allowed drop.
#[derive(Debug, Clone, PartialEq)]
pub struct Regression {
    pub metric: &'static str,
    pub current: Option<f64>,
    pub baseline: Option<f64>,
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

/// nDCG@5 with gains 0–3 and unjudged results counted as 0.
pub fn ndcg_at_5(ranked_relevances: &[i32], all_judged: &[i32]) -> f64 {
    let mut ideal: Vec<i32> = all_judged.to_vec();
    ideal.sort_unstable_by(|left, right| right.cmp(left));
    let ideal = dcg(ideal.into_iter().take(5));
    if ideal <= 0.0 {
        return 0.0;
    }
    let actual = dcg(ranked_relevances.iter().take(5).copied());
    (actual / ideal).clamp(0.0, 1.0)
}

/// Hit rate: at least one of the top 5 results has relevance >= 2.
pub fn hit_at_5(ranked_relevances: &[i32]) -> bool {
    ranked_relevances.iter().take(5).any(|value| *value >= 2)
}

fn system_actor() -> RequestActor {
    RequestActor {
        actor: Actor {
            user_id: UserId::new("system:eval".to_owned()),
            banned: false,
            is_platform_admin: false,
            restriction: None,
        },
        credential: Credential::Session {
            session_id: "system-eval".to_owned(),
        },
        client: None,
        default_space_id: None,
    }
}

fn summarize(mut queries: Vec<EvalQueryScore>) -> EvalReport {
    queries.sort_by(|left, right| left.query.cmp(&right.query));
    let mean_ndcg5 = (!queries.is_empty())
        .then(|| queries.iter().map(|row| row.ndcg5).sum::<f64>() / queries.len() as f64);
    let hit_rate = (!queries.is_empty())
        .then(|| queries.iter().filter(|row| row.hit).count() as f64 / queries.len() as f64);
    EvalReport {
        mean_ndcg5,
        hit_rate,
        queries,
    }
}

/// Run the evaluation over every distinct judged query.
pub async fn run(ctx: &AppCtx) -> AppResult<EvalReport> {
    let rows = search_judgments::all(&ctx.pool).await?;
    let mut by_query: HashMap<String, Vec<search_judgments::JudgmentRow>> = HashMap::new();
    for row in rows {
        by_query.entry(row.query.clone()).or_default().push(row);
    }
    let who = system_actor();
    let mut scores = Vec::new();

    let mut queries: Vec<String> = by_query.keys().cloned().collect();
    queries.sort();
    for query in queries {
        let Some(rows) = by_query.get(&query) else {
            continue;
        };
        let judged: HashMap<&str, i32> = rows
            .iter()
            .map(|row| (row.record_id.as_str(), row.relevance))
            .collect();
        let all_judged: Vec<i32> = rows.iter().map(|row| row.relevance).collect();
        let response = knowledge::search_with_options(
            ctx,
            &who,
            SearchParams {
                query: query.clone(),
                scope: Scope::Commons,
                space: None,
                tags: Vec::new(),
                target_product: None,
                limit: 20,
            },
            SearchOptions {
                record_log: false,
                consume_quota: false,
                explain: false,
                ..SearchOptions::default()
            },
        )
        .await?;
        let ranked: Vec<i32> = response
            .response
            .results
            .iter()
            .map(|hit| judged.get(hit.id.as_str()).copied().unwrap_or(0))
            .collect();
        scores.push(EvalQueryScore {
            query,
            judgments: rows.len(),
            ndcg5: ndcg_at_5(&ranked, &all_judged),
            hit: hit_at_5(&ranked),
        });
    }
    Ok(summarize(scores))
}

/// Compare two reports and return every mean that dropped too far.
pub fn regressions(
    current: &EvalReport,
    baseline: &EvalReport,
    options: EvalOptions,
) -> Vec<Regression> {
    let mut out = Vec::new();
    for (metric, current_value, baseline_value) in [
        ("mean_ndcg5", current.mean_ndcg5, baseline.mean_ndcg5),
        ("hit_rate", current.hit_rate, baseline.hit_rate),
    ] {
        if let (Some(current_value), Some(baseline_value)) = (current_value, baseline_value)
            && current_value + options.max_drop < baseline_value
        {
            out.push(Regression {
                metric,
                current: Some(current_value),
                baseline: Some(baseline_value),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ndcg_matches_a_known_value() {
        // DCG = 7/1 + 3/log2(3) + 1/log2(4) = 7 + 1.892789 + 0.5 = 9.392789
        // Ideal (3,2,1): 7 + 3/1.584963 + 1/2 = 10.892789
        let value = ndcg_at_5(&[3, 2, 1], &[3, 2, 1]);
        assert!((value - 1.0).abs() < 1e-12);
        let swapped = ndcg_at_5(&[1, 2, 3], &[3, 2, 1]);
        assert!(swapped > 0.0 && swapped < 1.0);
        assert_eq!(ndcg_at_5(&[0, 0], &[0, 0]), 0.0);
        assert_eq!(ndcg_at_5(&[0], &[3]), 0.0);
    }

    #[test]
    fn hit_at_five_requires_relevance_two() {
        assert!(hit_at_5(&[0, 0, 2, 0, 0]));
        assert!(!hit_at_5(&[1, 1, 1, 1, 1]));
        assert!(!hit_at_5(&[0, 0, 0, 0, 0, 3]));
    }

    #[test]
    fn baseline_drop_marks_a_regression() {
        let current = EvalReport {
            mean_ndcg5: Some(0.70),
            hit_rate: Some(0.80),
            queries: Vec::new(),
        };
        let baseline = EvalReport {
            mean_ndcg5: Some(0.73),
            hit_rate: Some(0.81),
            queries: Vec::new(),
        };
        let regressed = regressions(&current, &baseline, EvalOptions { max_drop: 0.02 });
        assert_eq!(regressed.len(), 1);
        assert_eq!(regressed[0].metric, "mean_ndcg5");

        let allowed = regressions(&current, &baseline, EvalOptions { max_drop: 0.05 });
        assert!(allowed.is_empty());
    }
}
