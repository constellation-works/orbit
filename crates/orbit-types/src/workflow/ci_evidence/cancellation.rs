//! The one rule that classifies a cancelled job or run as inconclusive evidence.

use serde_json::Value;

use super::CONCURRENCY_CANCELLATION_FIELD;

/// The concurrency-cancellation annotation collection attached to this job.
#[must_use]
pub fn job_concurrency_cancellation(job: &Value) -> Option<&str> {
    job.get(CONCURRENCY_CANCELLATION_FIELD)
        .and_then(Value::as_str)
}

/// A cancelled job with no failed step is not a repair target: GitHub often
/// reports `steps: []` and 404s the job log. Neither is a job a workflow
/// concurrency group cancelled for a newer run: its interrupted step reads as
/// failed and its log is often incomplete, but nothing in it failed. Either
/// way cancellation is still not a pass.
#[must_use]
pub fn job_is_inconclusive_cancellation(job: &Value) -> bool {
    job.get("conclusion").and_then(Value::as_str) == Some("cancelled")
        && (job
            .get("failed_steps")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
            || job_concurrency_cancellation(job).is_some())
}

/// Whether a failure row is inconclusive cancellation evidence: an explicit
/// `inconclusive` evidence state, or every listed job is an inconclusive
/// cancellation. With no listed jobs, only an investigated cancelled run
/// qualifies, since an unexpanded one might still hide failed steps.
#[must_use]
pub fn is_inconclusive_cancellation(failure: &Value) -> bool {
    if failure.get("evidence_state").and_then(Value::as_str) == Some("inconclusive") {
        return true;
    }
    match failure.get("failed_jobs").and_then(Value::as_array) {
        Some(jobs) if !jobs.is_empty() => jobs.iter().all(job_is_inconclusive_cancellation),
        Some(_) | None => {
            failure.get("conclusion").and_then(Value::as_str) == Some("cancelled")
                && failure.get("investigated").and_then(Value::as_bool) == Some(true)
        }
    }
}
