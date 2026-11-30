//! Experiment operations needed by claimed-leaf execution.

use orbit_common::OrbitError;
use orbit_types::workflow::CapturedExperiments;
use serde_json::Value;

/// The experiment operations job code calls, implemented by `experiment`.
pub(crate) trait JobExperimentPort {
    /// Freeze a claimed leaf's treatment crew once on the executing host.
    /// Implemented by experiment.
    fn install_job_claimed_experiment_crew(&self, input: &mut Value) -> Result<(), OrbitError>;

    /// Refuse a missing, mismatched or invalid owner capture for claimed task
    /// `task_id`, before any dispatch can read config. Implemented by
    /// experiment.
    fn validate_job_experiment_capture(
        &self,
        capture: Option<&CapturedExperiments>,
        task_id: &str,
    ) -> Result<(), OrbitError>;
}
