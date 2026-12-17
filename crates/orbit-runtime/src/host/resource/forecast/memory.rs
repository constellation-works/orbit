//! The forecast's memory at one minute: a high quantile of the deliveries'
//! summed memory, not the sum of their 90th percentiles.
//!
//! Each profiled delivery `i` alive with chance `s_i` contributes its
//! 90th-percentile memory `p_i · s_i`, its mean `μ_i · s_i` and the variance
//! of "alive with chance `s_i`, then drawn from that minute's deliveries",
//! `s_i · σ_i² + s_i · (1 − s_i) · μ_i²`. The deliveries' memory is
//! treated as independent, so their sum is about normal:
//!
//! ```text
//! M(t) = flat + clamp(Σ μ_i·s_i + z · sqrt(Σ var_i), max p_i·s_i, Σ p_i·s_i)
//! ```
//!
//! The clamp keeps one delivery at exactly its 90th percentile and never
//! forecasts more than the sum of percentiles did. `flat` is what is counted
//! as measured: the baseline and deliveries held at their current use.

use crate::host::resource::profile::ProfileMinute;

/// The normal quantile of the summed memory: its 95th percentile, above the
/// 90th each delivery is read at.
///
/// The target is that the covered cohort's measured memory exceeds the
/// forecast in at most 5% of minutes, as a 95th-percentile bound promises (the
/// dashboard marks an under-rate above 10%). It is not met today: over the newest
/// 5,000 recorded forecasts the covered cohort measured above the forecast
/// 13.5% of minutes at +5m, 15.5% at +10m, 18.0% at +20m and 22.2% at +30m,
/// because concurrent deliveries share build and test phases and are not
/// independent. Recorded forecasts keep only their summed bytes, not these
/// terms, so a different `z` or aggregation cannot be replayed against that
/// history; change it only with a replay that meets the target at every offset.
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

#[cfg(test)]
mod tests {
    use super::*;

    fn minute(p90: f64, mean: f64, stddev: f64) -> ProfileMinute {
        ProfileMinute {
            minute: 0,
            alive: 1.0,
            cpu_cores: 0.0,
            cpu_stddev: 0.0,
            memory_bytes: p90 as u64,
            memory_mean_bytes: mean,
            memory_stddev_bytes: stddev,
        }
    }

    #[test]
    fn one_delivery_forecasts_at_its_p90() {
        let terms = MemoryTerms::default().with_profiled(&minute(10e9, 6e9, 2e9), 1.0);
        assert_eq!(terms.bytes(), 10e9);
    }

    #[test]
    fn summed_forecast_stays_between_the_largest_p90_and_their_sum() {
        let mut terms = MemoryTerms::default();
        for _ in 0..8 {
            terms.add_profiled(&minute(10e9, 6e9, 2e9), 1.0);
        }
        // mean 48 GB + 1.645 * sqrt(8 * 4e18) lands under the 80 GB sum.
        let expected = 48e9 + MEMORY_SUM_Z * (8.0 * 4e18_f64).sqrt();
        assert_eq!(terms.bytes(), expected.round());
        assert!(terms.bytes() < 80e9);
    }

    #[test]
    fn flat_bytes_are_added_without_spread() {
        let mut terms = MemoryTerms::default();
        terms.add_flat(3e9);
        terms.add_profiled(&minute(10e9, 6e9, 2e9), 1.0);
        assert_eq!(terms.bytes(), 13e9);
    }
}
