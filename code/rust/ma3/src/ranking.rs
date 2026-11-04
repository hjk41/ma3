//! Scheme B "Gate-Then-Nudge" ranking (design/12), ported from Python.
//!
//! Pure arithmetic over relevance/votes/flags. No I/O, so both lexical and
//! hybrid search paths share the exact same ordering and explanations.
use chrono::{DateTime, Utc};
use serde::Serialize;

pub const LABEL_VERIFIED: &str = "verified";
pub const LABEL_UNKNOWN: &str = "unknown";
pub const LABEL_LEANING_WRONG: &str = "leaning_wrong";
pub const LABEL_CLEARLY_WRONG: &str = "clearly_wrong";

#[derive(Clone, Debug)]
pub struct RankingConfig {
    pub wilson_z: f64,
    pub t_high: f64,
    pub t_mid: f64,
    pub t_floor: f64,
    pub rel_min: f64,
    pub epsilon: f64,
    pub delta: f64,
    pub q_verified: f64,
    pub q_lean: f64,
    pub recency_tau_days: f64,
    pub hide_clearly_wrong: bool,
}

impl Default for RankingConfig {
    fn default() -> Self {
        Self {
            wilson_z: 1.96,
            t_high: 0.65,
            t_mid: 0.5,
            t_floor: 0.25,
            rel_min: 0.35,
            epsilon: 0.05,
            delta: 0.10,
            q_verified: 0.02,
            q_lean: 0.02,
            recency_tau_days: 180.0,
            hide_clearly_wrong: true,
        }
    }
}

impl RankingConfig {
    pub fn cap(&self) -> f64 {
        self.rel_min - self.delta
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        let q = self.q_verified.max(self.q_lean);
        anyhow::ensure!(
            2.0 * q < self.epsilon && self.epsilon < self.delta,
            "ranking invariant violated: 2*max(q) must be < epsilon < delta"
        );
        anyhow::ensure!(
            (0.0..=1.0).contains(&self.t_floor)
                && self.t_floor < self.t_mid
                && self.t_mid < self.t_high
                && self.t_high <= 1.0,
            "ranking thresholds must satisfy 0<=floor<mid<high<=1"
        );
        anyhow::ensure!(
            self.q_verified >= 0.0 && self.q_lean >= 0.0,
            "q values are magnitudes"
        );
        anyhow::ensure!(
            self.rel_min > 0.0 && self.rel_min <= 1.0,
            "rel_min must be in (0,1]"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Default)]
pub struct RankInput {
    pub record_id: String,
    pub relevance: f64,
    pub up: i64,
    pub down: i64,
    pub superseded: bool,
    pub refuted: bool,
    pub verified_override: bool,
    pub created_at: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RankResult {
    pub record_id: String,
    pub relevance: f64,
    pub rel_eff: f64,
    pub capped: bool,
    pub label: String,
    pub wilson_l: f64,
    pub wilson_u: f64,
    pub q: f64,
    pub final_score: f64,
    pub wrong_tier: i32,
    pub recency: f64,
}

impl RankResult {
    pub fn is_wrong(&self) -> bool {
        self.wrong_tier == 1
    }

    pub fn explain(&self) -> serde_json::Value {
        serde_json::json!({
            "relevance": round6(self.relevance),
            "rel_eff": round6(self.rel_eff),
            "capped": self.capped,
            "label": self.label,
            "wilson_L": round6(self.wilson_l),
            "wilson_U": round6(self.wilson_u),
            "Q": round6(self.q),
            "final_score": round6(self.final_score),
            "wrong_tier": self.wrong_tier,
            "recency": round6(self.recency),
        })
    }
}

fn round6(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

pub fn wilson_bounds(up: i64, down: i64, z: f64) -> (f64, f64) {
    let n = (up + down) as f64;
    if n <= 0.0 {
        return (0.0, 1.0);
    }
    let phat = up as f64 / n;
    let z2 = z * z;
    let denom = 1.0 + z2 / n;
    let center = phat + z2 / (2.0 * n);
    let margin = z * (((phat * (1.0 - phat) + z2 / (4.0 * n)) / n).sqrt());
    (
        ((center - margin) / denom).max(0.0),
        ((center + margin) / denom).min(1.0),
    )
}

pub fn correctness_label(
    up: i64,
    down: i64,
    superseded: bool,
    refuted: bool,
    verified_override: bool,
    config: &RankingConfig,
) -> (String, f64, f64) {
    let (low, high) = wilson_bounds(up, down, config.wilson_z);
    if superseded || refuted || high <= config.t_floor {
        return (LABEL_CLEARLY_WRONG.into(), low, high);
    }
    if verified_override || low >= config.t_high {
        return (LABEL_VERIFIED.into(), low, high);
    }
    if high < config.t_mid {
        return (LABEL_LEANING_WRONG.into(), low, high);
    }
    (LABEL_UNKNOWN.into(), low, high)
}

pub fn recency(created_at: Option<&str>, tau_days: f64, now: DateTime<Utc>) -> f64 {
    let Some(raw) = created_at else { return 0.0 };
    let Ok(parsed) = DateTime::parse_from_rfc3339(raw) else {
        return 0.0;
    };
    let age_days = ((now - parsed.with_timezone(&Utc)).num_seconds() as f64 / 86400.0).max(0.0);
    (-age_days / if tau_days > 0.0 { tau_days } else { 180.0 }).exp()
}

pub fn score_one(input: &RankInput, config: &RankingConfig, now: DateTime<Utc>) -> RankResult {
    let (label, low, high) = correctness_label(
        input.up,
        input.down,
        input.superseded,
        input.refuted,
        input.verified_override,
        config,
    );
    let wrong = label == LABEL_CLEARLY_WRONG;
    let effective = if wrong {
        input.relevance.min(config.cap())
    } else {
        input.relevance
    };
    let q = if label == LABEL_VERIFIED {
        config.q_verified
    } else if label == LABEL_LEANING_WRONG {
        -config.q_lean
    } else {
        0.0
    };
    RankResult {
        record_id: input.record_id.clone(),
        relevance: input.relevance,
        rel_eff: effective,
        capped: effective < input.relevance,
        label,
        wilson_l: low,
        wilson_u: high,
        q,
        final_score: effective + q,
        wrong_tier: if wrong { 1 } else { 0 },
        recency: recency(input.created_at.as_deref(), config.recency_tau_days, now),
    }
}

pub fn rank(
    inputs: &[RankInput],
    config: &RankingConfig,
    now: DateTime<Utc>,
) -> Vec<RankResult> {
    let mut results: Vec<_> = inputs.iter().map(|input| score_one(input, config, now)).collect();
    results.sort_by(|a, b| {
        a.wrong_tier
            .cmp(&b.wrong_tier)
            .then_with(|| b.final_score.total_cmp(&a.final_score))
            .then_with(|| b.recency.total_cmp(&a.recency))
            .then_with(|| a.record_id.cmp(&b.record_id))
    });
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cold_start_is_unknown_and_not_capped() {
        let config = RankingConfig::default();
        let (label, low, high) = correctness_label(0, 0, false, false, false, &config);
        assert_eq!(label, LABEL_UNKNOWN);
        assert_eq!((low, high), (0.0, 1.0));
    }

    #[test]
    fn superseded_forces_clearly_wrong_and_cap() {
        let config = RankingConfig::default();
        let result = score_one(
            &RankInput {
                record_id: "r".into(),
                relevance: 0.9,
                superseded: true,
                ..Default::default()
            },
            &config,
            Utc::now(),
        );
        assert_eq!(result.label, LABEL_CLEARLY_WRONG);
        assert_eq!(result.rel_eff, config.cap());
        assert!(result.capped);
    }

    #[test]
    fn strong_feedback_is_verified() {
        let config = RankingConfig::default();
        let (label, _, _) = correctness_label(20, 0, false, false, false, &config);
        assert_eq!(label, LABEL_VERIFIED);
    }

    #[test]
    fn ordering_is_deterministic() {
        let config = RankingConfig::default();
        let inputs = vec![
            RankInput { record_id: "b".into(), relevance: 0.8, ..Default::default() },
            RankInput { record_id: "a".into(), relevance: 0.8, ..Default::default() },
        ];
        let ranked = rank(&inputs, &config, Utc::now());
        assert_eq!(ranked[0].record_id, "a");
    }

    #[test]
    fn invalid_config_is_rejected() {
        let mut config = RankingConfig::default();
        config.epsilon = 0.5;
        assert!(config.validate().is_err());
    }
}
