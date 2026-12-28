//! Cross-run aggregation of the historical knowledge metrics persisted on
//! each job run, served by `GET /api/metrics/knowledge` through
//! `Command::knowledge_metrics`.
//!
//! The persisted [`orbit_types::workflow::KnowledgeRunMetrics`] type and the
//! `JobRun::knowledge_metrics` field stay in `orbit-types`. The v1
//! pack-compression path was dropped with the tool, and no builtin feeds the
//! read-token counters any more, so [`aggregate`] serves historical records:
//! it still reads persisted `double_read_rate` values from old job runs.

use orbit_types::telemetry::FigureCoverage;
use orbit_types::workflow::JobRun;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RatioSummary {
    pub mean: f64,
    pub p50: f64,
    pub p90: f64,
    pub min: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DoubleReadSummary {
    pub mean_rate: f64,
    pub runs_over_fifty_percent: u64,
    pub measured_runs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TokenInputSummary {
    pub with_pack_avg: f64,
    pub without_pack_avg: f64,
    pub estimated_savings: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct KnowledgeStatsSummary {
    /// Runs that recorded knowledge metrics.
    pub total_runs: u64,
    pub pack_runs: u64,
    pub fallback_runs: u64,
    pub fallback_rate: f64,
    pub compression: Option<RatioSummary>,
    pub double_read: DoubleReadSummary,
    pub total_llm_input_tokens: TokenInputSummary,
    pub coverage: KnowledgeCoverage,
}

/// What each part of the summary covers.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct KnowledgeCoverage {
    /// The runs read, split into pack and fallback runs.
    pub runs: FigureCoverage,
    /// The measured runs behind `compression`.
    pub compression: FigureCoverage,
    /// The measured runs behind `double_read`.
    pub double_read: FigureCoverage,
}

/// Summarize the runs that recorded knowledge metrics. The other runs are
/// counted in the coverage, never averaged as zero.
pub fn aggregate(runs: &[JobRun]) -> KnowledgeStatsSummary {
    let metrics = runs
        .iter()
        .filter_map(|run| run.knowledge_metrics.as_ref())
        .collect::<Vec<_>>();

    let total_runs = metrics.len() as u64;
    let pack_runs = metrics.iter().filter(|m| m.knowledge_pack_used).count() as u64;
    let fallback_runs = total_runs.saturating_sub(pack_runs);
    let fallback_rate = ratio(fallback_runs, total_runs).unwrap_or(0.0);

    let compression_values = metrics
        .iter()
        .filter_map(|m| m.compression_ratio)
        .collect::<Vec<_>>();
    // Rows without a stored gauge are skipped (ORB-10828).
    let double_read_values = metrics
        .iter()
        .filter_map(|m| m.double_read_rate)
        .collect::<Vec<_>>();
    let with_pack_tokens = metrics
        .iter()
        .filter(|m| m.knowledge_pack_used)
        .map(|m| m.total_llm_input_tokens as f64)
        .collect::<Vec<_>>();
    let without_pack_tokens = metrics
        .iter()
        .filter(|m| !m.knowledge_pack_used)
        .map(|m| m.total_llm_input_tokens as f64)
        .collect::<Vec<_>>();

    let measured = |values: &[f64], reason: &str| {
        let counted = values.len() as u64;
        FigureCoverage::new("job_run", counted, 1).excluding(reason, total_runs - counted)
    };
    let coverage = KnowledgeCoverage {
        runs: FigureCoverage::new("job_run", total_runs, 2)
            .excluding("no_knowledge_metrics", runs.len() as u64 - total_runs),
        compression: measured(&compression_values, "no_compression_ratio"),
        double_read: measured(&double_read_values, "no_double_read_rate"),
    };

    KnowledgeStatsSummary {
        total_runs,
        pack_runs,
        fallback_runs,
        fallback_rate,
        compression: summarize_ratios(&compression_values),
        double_read: DoubleReadSummary {
            mean_rate: mean(&double_read_values),
            runs_over_fifty_percent: double_read_values
                .iter()
                .filter(|value| **value > 0.5)
                .count() as u64,
            measured_runs: double_read_values.len() as u64,
        },
        total_llm_input_tokens: TokenInputSummary {
            with_pack_avg: mean(&with_pack_tokens),
            without_pack_avg: mean(&without_pack_tokens),
            estimated_savings: estimate_savings(&with_pack_tokens, &without_pack_tokens),
        },
        coverage,
    }
}

fn summarize_ratios(values: &[f64]) -> Option<RatioSummary> {
    if values.is_empty() {
        return None;
    }

    let mut sorted = values.to_vec();
    sorted.sort_by(|left, right| left.partial_cmp(right).unwrap_or(Ordering::Equal));
    Some(RatioSummary {
        mean: mean(&sorted),
        p50: percentile(&sorted, 50),
        p90: percentile(&sorted, 90),
        min: sorted[0],
    })
}

/// The share of input tokens pack runs saved, or `None` without runs of both
/// kinds to compare.
fn estimate_savings(with_pack: &[f64], without_pack: &[f64]) -> Option<f64> {
    let without_pack_avg = mean(without_pack);
    (!with_pack.is_empty() && without_pack_avg > 0.0)
        .then(|| 1.0 - (mean(with_pack) / without_pack_avg))
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.iter().sum::<f64>() / values.len() as f64
}

fn percentile(sorted: &[f64], pct: usize) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((pct as f64 / 100.0) * sorted.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[index]
}

fn ratio(numerator: u64, denominator: u64) -> Option<f64> {
    (denominator != 0).then_some(numerator as f64 / denominator as f64)
}
