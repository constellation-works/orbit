//! What the backlog forecast reads about recorded deliveries.

use orbit_types::workflow::{self, JobRun};

/// Whether a recorded run contributes a delivery's enforced review mode,
/// excluding coordinator, pilot and after-landing review work.
pub(crate) fn is_forecast_delivery_run(run: &JobRun) -> bool {
    !matches!(
        run.job_id.as_str(),
        workflow::TASK_AUTO_PIPELINE_JOB
            | workflow::TASK_GATE_PIPELINE_JOB
            | workflow::WORKSPACE_AUTO_PIPELINE_JOB
            | workflow::WORKSPACE_PULL_PIPELINE_JOB
    ) && (workflow::is_delivery_leaf_job(&run.job_id)
        || run
            .input
            .as_ref()
            .and_then(|input| input.get("review"))
            .is_some())
}
