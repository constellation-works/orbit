//! A calibrated tail estimate of summed profiled memory, floored by the
//! largest survival-weighted profile p90.
//!
//! Each delivery contributes survival-weighted mean and p90, and variance
//! `s · σ² + s · (1 − s) · μ²`. The summed variance assumes independent
//! deliveries. Flat measured memory is added after the profiled estimate.

use orbit_store::contract::ForecastMemoryTerms;

use crate::host::resource::profile::ProfileMinute;

/// Tail multiplier calibrated by replaying recorded terms against attributed
/// memory on dk-server-2 (2026-12-24 through 2026-12-28). The replay of
/// 2,898 paired points at +5/+10/+20/+30 minutes gave under-rates of
/// 1.6%, 3.0%, 3.7%, and 4.8%, respectively. Removing the survival-weighted
/// p90 sum ceiling prevents it clipping the tail estimate. This is an empirical
/// estimate, not a guaranteed p95; observed admissions affect the replay.
pub(crate) const MEMORY_SUM_Z: f64 = 2.6;

/// What the forecast holds of memory at one minute.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct MemoryTerms {
    flat: f64,
    p90_sum: f64,
    p90_max: f64,
    mean_sum: f64,
    variance_sum: f64,
}

impl MemoryTerms {
    /// These terms with a delivery described by `minute` added.
    pub(crate) fn with_profiled(mut self, minute: &ProfileMinute, alive: f64) -> Self {
        self.add_profiled(minute, alive);
        self
    }

    /// The forecast, `M(t)`, in whole bytes.
    pub(crate) fn bytes(&self) -> f64 {
        let quantile = self.mean_sum + MEMORY_SUM_Z * self.variance_sum.max(0.0).sqrt();
        (self.flat + quantile.max(self.p90_max)).round()
    }

    /// These terms as a forecast point records them.
    pub(crate) fn recorded(&self) -> ForecastMemoryTerms {
        ForecastMemoryTerms {
            flat: self.flat,
            mean_sum: self.mean_sum,
            variance_sum: self.variance_sum,
            p90_sum: self.p90_sum,
            p90_max: self.p90_max,
        }
    }

    fn dominates(&self, other: &Self) -> bool {
        self.mean_sum >= other.mean_sum
            && self.variance_sum >= other.variance_sum
            && self.p90_max >= other.p90_max
    }

    /// Count `bytes` as they are, without spread.
    pub(crate) fn add_flat(&mut self, bytes: f64) {
        self.flat += bytes;
    }

    /// Count a delivery described by `minute`, alive with chance `alive`.
    pub(crate) fn add_profiled(&mut self, minute: &ProfileMinute, alive: f64) {
        let p90 = minute.memory_bytes as f64 * alive;
        let mean = minute.memory_mean_bytes;
        self.p90_sum += p90;
        self.p90_max = self.p90_max.max(p90);
        self.mean_sum += mean * alive;
        self.variance_sum +=
            alive * minute.memory_stddev_bytes.powi(2) + alive * (1.0 - alive) * mean.powi(2);
    }
}

/// The viable combinations of mutually exclusive pending reservations at a minute.
#[derive(Debug, Clone)]
pub(crate) struct MemoryScenarios(Vec<MemoryTerms>);

impl MemoryScenarios {
    pub(crate) fn new(terms: MemoryTerms) -> Self {
        Self(vec![terms])
    }

    pub(crate) fn worst(&self) -> MemoryTerms {
        self.0
            .iter()
            .copied()
            .max_by(|a, b| a.bytes().total_cmp(&b.bytes()))
            .unwrap_or_default()
    }

    pub(crate) fn bytes(&self) -> f64 {
        self.worst().bytes()
    }

    pub(crate) fn add_alternatives(&mut self, alternatives: &[(ProfileMinute, f64)]) {
        if alternatives.is_empty() {
            return;
        }
        let mut next: Vec<MemoryTerms> = Vec::new();
        for base in &self.0 {
            for (minute, alive) in alternatives {
                let candidate = base.with_profiled(minute, *alive);
                // Dominated combinations cannot win now or after further additions.
                if next.iter().any(|other| other.dominates(&candidate)) {
                    continue;
                }
                next.retain(|other| !candidate.dominates(other));
                next.push(candidate);
            }
        }
        self.0 = next;
    }

    pub(crate) fn add_flat(&mut self, bytes: f64) {
        for terms in &mut self.0 {
            terms.add_flat(bytes);
        }
    }

    pub(crate) fn add_profiled(&mut self, minute: &ProfileMinute, alive: f64) {
        for terms in &mut self.0 {
            terms.add_profiled(minute, alive);
        }
    }
}
