//! A normal-model estimate of the profiled deliveries' summed memory, clamped
//! between the maximum and sum of their survival-weighted profile p90s.
//!
//! Each profiled delivery `i` alive with chance `s_i` contributes its
//! 90th-percentile memory `p_i · s_i`, its mean `μ_i · s_i` and the variance
//! of "alive with chance `s_i`, then drawn from that minute's deliveries",
//! `s_i · σ_i² + s_i · (1 − s_i) · μ_i²`. The deliveries' memory is
//! treated as independent, so their sum is approximated as normal:
//!
//! ```text
//! M(t) = flat + clamp(Σ μ_i·s_i + z · sqrt(Σ var_i), max p_i·s_i, Σ p_i·s_i)
//! ```
//!
//! With one profiled delivery, the clamp returns its profile p90 multiplied by
//! survival, which is below the unweighted profile p90 when survival is below
//! one. `flat` is measured baseline and deliveries held at current use, added
//! after the clamp.

use orbit_store::contract::ForecastMemoryTerms;

use crate::host::resource::profile::ProfileMinute;

/// Before the clamp, `mean_sum + 1.645 * sqrt(variance_sum)` is a normal-model
/// p95 estimate of summed memory. `bytes()` adds `flat` to that estimate
/// clamped between the maximum and sum of survival-weighted profile p90s; the
/// final saved value is a clamped estimate, not a measured or guaranteed p95.
///
/// The covered-cohort target is that measured memory exceeds the saved forecast
/// in at most 5% of paired minutes (the dashboard marks rates above 10%). In a
/// historical `dk-server-2` enforce cohort of 5,000 forecasts since
/// 2026-12-05T18:32:01Z, with a 75% memory admission threshold, under-rates were
/// 13.5% (+5m, n=4,962), 15.5% (+10m, n=4,949), 18.0% (+20m, n=4,934) and 22.2%
/// (+30m, n=4,892). These dated measurements do not establish a cause. Shared
/// build and test phases may contribute, but that explanation has not been
/// isolated or replayed. Forecasts recorded then keep only summed bytes; newer
/// ones also keep these terms. Change `z` or the aggregation only with a replay
/// over recorded terms that meets the target at every offset.
pub(crate) const MEMORY_SUM_Z: f64 = 1.645;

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
        (self.flat + quantile.max(self.p90_max).min(self.p90_sum)).round()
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
