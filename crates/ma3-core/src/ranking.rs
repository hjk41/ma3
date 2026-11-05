//! Relevance fusion and correctness scoring (pure functions).
//!
//! This is the v2 adaptation of the v1 "gate-then-nudge" model: relevance
//! decides the order, and correctness signals only nudge scores that are close.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};

use crate::error::CoreError;
use crate::model::RecordId;

pub const LABEL_CLEARLY_WRONG: &str = "clearly_wrong";
pub const LABEL_VERIFIED: &str = "verified";
pub const LABEL_LEANING_WRONG: &str = "leaning_wrong";
pub const LABEL_UNKNOWN: &str = "unknown";

/// Default reciprocal-rank-fusion constant.
pub const RRF_K: f64 = 60.0;

/// Absolute floor for the vector channel. With the instruction-prefixed query
/// embedding, unrelated records still reach cosine ~0.37–0.44 on production
/// data, so anything below this is treated as noise.
pub const VECTOR_FLOOR: f64 = 0.45;
/// A vector hit must also reach this fraction of the best vector score.
pub const VECTOR_RELATIVE: f64 = 0.8;

/// Absolute floor for the trigram (keyword) channel.
pub const TRIGRAM_FLOOR: f64 = 0.30;
/// A trigram hit must also reach this fraction of the best trigram score. Short
/// mixed queries ("esp32掉电") have few trigrams, so an unrelated word sharing
/// "esp" already scores 0.375 while the real matches score 0.625.
pub const TRIGRAM_RELATIVE: f64 = 0.75;

/// Minimum trigram word similarity, given the best score of the query.
pub fn trigram_threshold(best: f64) -> f64 {
    TRIGRAM_FLOOR.max(best * TRIGRAM_RELATIVE)
}

/// Minimum cosine similarity a vector hit needs, given the best score of the
/// query: `max(VECTOR_FLOOR, best * VECTOR_RELATIVE)`.
pub fn vector_threshold(best: f64) -> f64 {
    VECTOR_FLOOR.max(best * VECTOR_RELATIVE)
}

/// Tunable ranking parameters.
#[derive(Clone, Debug, PartialEq)]
pub struct RankingConfig {
    pub z: f64,
    pub t_high: f64,
    pub t_mid: f64,
    pub t_floor: f64,
    pub rel_min: f64,
    pub epsilon: f64,
    pub delta: f64,
    pub q_verified: f64,
    pub q_lean: f64,
    pub q_author_max: f64,
    pub q_private: f64,
}

impl Default for RankingConfig {
    fn default() -> Self {
        Self {
            z: 1.96,
            t_high: 0.65,
            t_mid: 0.5,
            t_floor: 0.25,
            rel_min: 0.35,
            epsilon: 0.05,
            delta: 0.10,
            q_verified: 0.015,
            q_lean: 0.015,
            q_author_max: 0.005,
            q_private: 0.01,
        }
    }
}

impl RankingConfig {
    /// Relevance cap applied to clearly-wrong records.
    pub fn cap(&self) -> f64 {
        self.rel_min - self.delta
    }

    /// Validate the configuration invariants.
    ///
    /// The maximum swing between two records is the largest positive q total
    /// (`q_verified + q_author_max + q_private`) plus the largest negative q
    /// (`q_lean`). It must stay strictly below `epsilon` so correctness can
    /// only reorder results whose relevance differs by less than `epsilon`.
    pub fn validate(&self) -> Result<(), CoreError> {
        let swing = self.q_verified + self.q_author_max + self.q_private + self.q_lean;

        if !(swing < self.epsilon && self.epsilon < self.delta) {
            return Err(CoreError::config(
                "ranking invariant violated: q_verified + q_author_max + q_private + q_lean \
                 must be < epsilon < delta",
            ));
        }
        if !(0.0..=1.0).contains(&self.t_floor)
            || self.t_floor >= self.t_mid
            || self.t_mid >= self.t_high
            || self.t_high > 1.0
        {
            return Err(CoreError::config(
                "ranking thresholds must satisfy 0 <= floor < mid < high <= 1",
            ));
        }
        if self.q_verified < 0.0
            || self.q_lean < 0.0
            || self.q_author_max < 0.0
            || self.q_private < 0.0
        {
            return Err(CoreError::config("q values are magnitudes"));
        }
        if !(self.rel_min > 0.0 && self.rel_min <= 1.0) {
            return Err(CoreError::config("rel_min must be in (0, 1]"));
        }
        if self.z <= 0.0 || !self.z.is_finite() {
            return Err(CoreError::config("z must be positive"));
        }
        Ok(())
    }
}

/// Weight of one attestation.
///
/// An author's own confirmations in the Commons never count.
pub fn attester_weight(is_author_in_commons: bool, reputation: u32) -> f64 {
    if is_author_in_commons {
        0.0
    } else {
        1.0 + (1.0 + f64::from(reputation)).log2().min(3.0)
    }
}

/// Wilson score interval for a fraction of (possibly weighted) votes.
pub fn wilson_bounds(up: f64, down: f64, z: f64) -> (f64, f64) {
    let n = up + down;
    if n <= 0.0 {
        return (0.0, 1.0);
    }
    let phat = (up / n).clamp(0.0, 1.0);
    let z2 = z * z;
    let denominator = 1.0 + z2 / n;
    let center = phat + z2 / (2.0 * n);
    let margin = z * (((phat * (1.0 - phat) + z2 / (4.0 * n)) / n).sqrt());
    (
        ((center - margin) / denominator).clamp(0.0, 1.0),
        ((center + margin) / denominator).clamp(0.0, 1.0),
    )
}

/// One record's inputs to the ranker.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RankInput {
    pub record_id: RecordId,
    pub relevance: f64,
    pub weighted_up: f64,
    pub weighted_down: f64,
    pub superseded: bool,
    pub author_reputation: u32,
    pub in_private_space: bool,
    pub published_at: Option<DateTime<Utc>>,
}

/// The scored result for one record.
#[derive(Clone, Debug, PartialEq)]
pub struct RankResult {
    pub record_id: RecordId,
    pub relevance: f64,
    pub rel_eff: f64,
    pub capped: bool,
    pub label: String,
    pub clearly_wrong: bool,
    pub wilson_l: f64,
    pub wilson_u: f64,
    pub q: f64,
    pub q_vote: f64,
    pub q_author: f64,
    pub q_private: f64,
    pub final_score: f64,
    pub weighted_up: f64,
    pub weighted_down: f64,
    pub author_reputation: u32,
    pub in_private_space: bool,
    pub published_at: Option<DateTime<Utc>>,
}

impl RankResult {
    pub fn is_clearly_wrong(&self) -> bool {
        self.clearly_wrong
    }

    /// All score components, for `/admin/search-lab`.
    pub fn explain(&self) -> serde_json::Value {
        serde_json::json!({
            "record_id": self.record_id.as_str(),
            "relevance": round6(self.relevance),
            "rel_eff": round6(self.rel_eff),
            "capped": self.capped,
            "label": self.label,
            "clearly_wrong": self.clearly_wrong,
            "wilson_L": round6(self.wilson_l),
            "wilson_U": round6(self.wilson_u),
            "weighted_up": round6(self.weighted_up),
            "weighted_down": round6(self.weighted_down),
            "q": round6(self.q),
            "q_vote": round6(self.q_vote),
            "q_author": round6(self.q_author),
            "q_private": round6(self.q_private),
            "final_score": round6(self.final_score),
            "author_reputation": self.author_reputation,
            "in_private_space": self.in_private_space,
            "published_at": self.published_at.map(|at| at.to_rfc3339()),
        })
    }
}

/// Score a single record.
pub fn score(input: &RankInput, config: &RankingConfig) -> RankResult {
    let (wilson_l, wilson_u) = wilson_bounds(input.weighted_up, input.weighted_down, config.z);

    let clearly_wrong = input.superseded || wilson_u <= config.t_floor;
    let label = if clearly_wrong {
        LABEL_CLEARLY_WRONG
    } else if wilson_l >= config.t_high {
        LABEL_VERIFIED
    } else if wilson_u < config.t_mid {
        LABEL_LEANING_WRONG
    } else {
        LABEL_UNKNOWN
    };

    let rel_eff = if clearly_wrong {
        input.relevance.min(config.cap())
    } else {
        input.relevance
    };

    let q_vote = if label == LABEL_VERIFIED {
        config.q_verified
    } else if label == LABEL_LEANING_WRONG {
        -config.q_lean
    } else {
        0.0
    };
    let q_author = config.q_author_max * (f64::from(input.author_reputation) / 10.0).min(1.0);
    let q_private = if input.in_private_space {
        config.q_private
    } else {
        0.0
    };
    let q = q_vote + q_author + q_private;

    RankResult {
        record_id: input.record_id.clone(),
        relevance: input.relevance,
        rel_eff,
        capped: rel_eff < input.relevance,
        label: label.to_owned(),
        clearly_wrong,
        wilson_l,
        wilson_u,
        q,
        q_vote,
        q_author,
        q_private,
        final_score: rel_eff + q,
        weighted_up: input.weighted_up,
        weighted_down: input.weighted_down,
        author_reputation: input.author_reputation,
        in_private_space: input.in_private_space,
        published_at: input.published_at,
    }
}

/// Score and sort many records.
///
/// Sort key: not-clearly-wrong first, then final score descending, then newest
/// publication first, then record id ascending.
pub fn rank(inputs: &[RankInput], config: &RankingConfig) -> Vec<RankResult> {
    let mut results: Vec<RankResult> = inputs.iter().map(|input| score(input, config)).collect();
    results.sort_by(|left, right| {
        left.clearly_wrong
            .cmp(&right.clearly_wrong)
            .then_with(|| right.final_score.total_cmp(&left.final_score))
            .then_with(|| right.published_at.cmp(&left.published_at))
            .then_with(|| left.record_id.cmp(&right.record_id))
    });
    results
}

/// Reciprocal-rank fusion over several ranked channels.
///
/// Identifier hits get an extra `1/k` contribution. Scores are normalized so
/// the best record has score 1.0.
pub fn rrf_fuse(
    channels: &[Vec<RecordId>],
    identifier_hits: &HashSet<RecordId>,
) -> Vec<(RecordId, f64)> {
    rrf_fuse_with_k(channels, identifier_hits, RRF_K)
}

/// Reciprocal-rank fusion with an explicit `k`.
pub fn rrf_fuse_with_k(
    channels: &[Vec<RecordId>],
    identifier_hits: &HashSet<RecordId>,
    k: f64,
) -> Vec<(RecordId, f64)> {
    let mut scores: HashMap<RecordId, f64> = HashMap::new();
    for channel in channels {
        for (index, id) in channel.iter().enumerate() {
            let rank = index as f64 + 1.0;
            *scores.entry(id.clone()).or_insert(0.0) += 1.0 / (k + rank);
        }
    }
    for id in identifier_hits {
        *scores.entry(id.clone()).or_insert(0.0) += 1.0 / k;
    }

    let max = scores.values().copied().fold(0.0, f64::max);
    let mut results: Vec<(RecordId, f64)> = scores
        .into_iter()
        .map(|(id, score)| {
            let normalized = if max > 0.0 { score / max } else { 0.0 };
            (id, normalized)
        })
        .collect();
    results.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| left.0.cmp(&right.0))
    });
    results
}

fn round6(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

#[cfg(test)]
mod tests {
    #[test]
    fn trigram_threshold_is_absolute_and_relative() {
        assert!((super::trigram_threshold(0.35) - 0.30).abs() < 1e-9);
        assert!((super::trigram_threshold(0.625) - 0.46875).abs() < 1e-9);
    }

    #[test]
    fn vector_threshold_is_absolute_and_relative() {
        assert!((super::vector_threshold(0.40) - 0.45).abs() < 1e-9);
        assert!((super::vector_threshold(0.513) - 0.45).abs() < 1e-9);
        assert!((super::vector_threshold(0.80) - 0.64).abs() < 1e-9);
    }

    use super::*;

    fn id(value: &str) -> RecordId {
        RecordId::new(value)
    }

    #[test]
    fn default_config_is_valid() {
        assert!(RankingConfig::default().validate().is_ok());
    }

    #[test]
    fn invalid_configs_are_rejected() {
        let epsilon_too_large = RankingConfig {
            epsilon: 0.5,
            ..RankingConfig::default()
        };
        assert!(epsilon_too_large.validate().is_err());

        let thresholds_out_of_order = RankingConfig {
            t_mid: 0.9,
            ..RankingConfig::default()
        };
        assert!(thresholds_out_of_order.validate().is_err());

        let negative_q = RankingConfig {
            q_verified: -0.01,
            ..RankingConfig::default()
        };
        assert!(negative_q.validate().is_err());

        let bad_rel_min = RankingConfig {
            rel_min: 0.0,
            ..RankingConfig::default()
        };
        assert!(bad_rel_min.validate().is_err());
    }

    #[test]
    fn swing_equal_to_epsilon_is_rejected() {
        let defaults = RankingConfig::default();
        let swing =
            defaults.q_verified + defaults.q_author_max + defaults.q_private + defaults.q_lean;
        let config = RankingConfig {
            epsilon: swing,
            ..RankingConfig::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn attester_weight_rules() {
        assert_eq!(attester_weight(true, 1_000), 0.0);
        assert_eq!(attester_weight(false, 0), 1.0);
        assert!((attester_weight(false, 1) - 2.0).abs() < 1e-12);
        assert!((attester_weight(false, 3) - 3.0).abs() < 1e-12);
        assert!((attester_weight(false, 1000) - 4.0).abs() < 1e-12);
    }

    #[test]
    fn wilson_bounds_degenerate_and_strong_cases() {
        assert_eq!(wilson_bounds(0.0, 0.0, 1.96), (0.0, 1.0));
        let (low, high) = wilson_bounds(20.0, 0.0, 1.96);
        assert!(low >= 0.65);
        assert!(high <= 1.0);
        let (low, high) = wilson_bounds(0.0, 20.0, 1.96);
        assert!(low <= 0.05);
        assert!(high <= 0.25);
        let (low, high) = wilson_bounds(1.5, 0.5, 1.96);
        assert!((0.0..=1.0).contains(&low));
        assert!((0.0..=1.0).contains(&high));
        assert!(low <= high);
    }

    #[test]
    fn correctness_never_reorders_far_apart_relevance() {
        let config = RankingConfig::default();
        let inputs = vec![
            RankInput {
                record_id: id("high"),
                relevance: 0.80,
                weighted_up: 0.0,
                weighted_down: 0.0,
                author_reputation: 0,
                ..RankInput::default()
            },
            RankInput {
                record_id: id("low"),
                relevance: 0.80 - config.epsilon - 0.01,
                weighted_up: 50.0,
                weighted_down: 0.0,
                author_reputation: 10,
                in_private_space: true,
                ..RankInput::default()
            },
        ];
        let ranked = rank(&inputs, &config);
        assert_eq!(ranked[0].record_id, id("high"));
    }

    #[test]
    fn superseded_always_sorts_after_non_superseded() {
        let config = RankingConfig::default();
        let inputs = vec![
            RankInput {
                record_id: id("old"),
                relevance: 1.0,
                superseded: true,
                ..RankInput::default()
            },
            RankInput {
                record_id: id("new"),
                relevance: 0.1,
                ..RankInput::default()
            },
        ];
        let ranked = rank(&inputs, &config);
        assert_eq!(ranked[0].record_id, id("new"));
        assert_eq!(ranked[1].label, LABEL_CLEARLY_WRONG);
    }

    #[test]
    fn verified_needs_strong_confirmations() {
        let config = RankingConfig::default();
        let result = score(
            &RankInput {
                record_id: id("r"),
                relevance: 0.9,
                weighted_up: 20.0,
                ..RankInput::default()
            },
            &config,
        );
        assert_eq!(result.label, LABEL_VERIFIED);
        assert!(result.explain()["q_vote"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn sort_ties_break_by_published_at_then_id() {
        let config = RankingConfig::default();
        let earlier = DateTime::from_timestamp(1_000, 0).unwrap();
        let later = DateTime::from_timestamp(2_000, 0).unwrap();
        let inputs = vec![
            RankInput {
                record_id: id("b"),
                relevance: 0.5,
                published_at: Some(earlier),
                ..RankInput::default()
            },
            RankInput {
                record_id: id("a"),
                relevance: 0.5,
                published_at: Some(earlier),
                ..RankInput::default()
            },
            RankInput {
                record_id: id("c"),
                relevance: 0.5,
                published_at: Some(later),
                ..RankInput::default()
            },
            RankInput {
                record_id: id("d"),
                relevance: 0.5,
                published_at: None,
                ..RankInput::default()
            },
        ];
        let ranked = rank(&inputs, &config);
        let order: Vec<_> = ranked.iter().map(|r| r.record_id.as_str()).collect();
        assert_eq!(order, vec!["c", "a", "b", "d"]);
    }

    #[test]
    fn rrf_fusion_adds_channels_and_identifier_bonus() {
        let channels = vec![vec![id("a"), id("b")], vec![id("b"), id("c")]];
        let hits = HashSet::from([id("c")]);
        let fused = rrf_fuse(&channels, &hits);
        assert_eq!(fused[0].0, id("c"));
        assert!((fused[0].1 - 1.0).abs() < 1e-12);
        assert!(fused.iter().all(|(_, score)| *score > 0.0 && *score <= 1.0));
        let by_id: HashMap<_, _> = fused.into_iter().collect();
        assert!(by_id[&id("c")] > by_id[&id("b")]);
        assert!(by_id[&id("b")] > by_id[&id("a")]);
    }

    #[test]
    fn rrf_is_empty_for_no_input() {
        assert!(rrf_fuse(&[], &HashSet::new()).is_empty());
    }
}
