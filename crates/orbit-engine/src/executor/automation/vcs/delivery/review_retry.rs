//! Review-watch access to the existing completion retry and read-deferral path.

use orbit_common::OrbitError;
use serde_json::{Value, json};
use std::time::Duration;

use super::auto_fix::{
    AutoFix, AutoFixPull, CiRerunRecovery, defer_throttled_read, owed_read_wait, recover_ci_rerun,
};
use crate::context::retry_wait::fixed_wait;
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle};
use crate::executor::automation::vcs::checks::rerun_diagnostic::CiRerunDiagnostic;
use crate::executor::automation::vcs::pr::answer::PullRequestStatus;

pub(in crate::executor::automation::vcs) enum ReviewCiRetryStep {
    Observe,
    PollAgain,
    Hold(String),
}

/// Retry CI only. This does not call repair admission, merge or change status.
pub(in crate::executor::automation::vcs) fn recover_review_ci(
    host: &(impl RunLifecycle + ReviewGate + HostEnvironment + ?Sized),
    input: &Value,
    task: &str,
    pr: &str,
    status: &PullRequestStatus,
    deadline_ms: u64,
) -> Result<ReviewCiRetryStep, OrbitError> {
    let mut retry_input = input.clone();
    retry_input["auto_fix"] = json!(true);
    retry_input["completion"] = json!("review");
    if let Some(base) = status.base_branch.as_ref() {
        retry_input["base"] = json!(base);
    }
    let execution = format!("review-ci-{task}-{pr}");
    let Some(auto_fix) = AutoFix::from_input(host, &retry_input, &[task.to_string()], &execution)?
    else {
        return Ok(ReviewCiRetryStep::Observe);
    };
    let Some(head) = status.head_sha.as_deref() else {
        return Ok(ReviewCiRetryStep::Observe);
    };
    if let Some(wait_ms) = owed_read_wait(host, &auto_fix, pr, head, Some(deadline_ms))? {
        fixed_wait(Duration::from_millis(wait_ms));
        return Ok(ReviewCiRetryStep::PollAgain);
    }
    let mut diagnostic: Option<CiRerunDiagnostic> = None;
    match recover_ci_rerun(
        host,
        AutoFixPull {
            auto_fix: &auto_fix,
            input: &retry_input,
            workspace_path: input["workspace_path"].as_str().unwrap_or_default(),
            pr_number: pr,
            status,
        },
        deadline_ms,
        false,
        &mut diagnostic,
    ) {
        // The watch reports; it does not stop on one unread policy.
        Ok(CiRerunRecovery::RequiredStop(error)) => {
            tracing::debug!(%error, "review CI retry policy unread");
            Ok(ReviewCiRetryStep::Observe)
        }
        Ok(CiRerunRecovery::Retried | CiRerunRecovery::BackingOff(_)) => {
            Ok(ReviewCiRetryStep::PollAgain)
        }
        Ok(
            CiRerunRecovery::Stopped(reason)
            | CiRerunRecovery::Held { reason, .. }
            | CiRerunRecovery::NoEditRerunFailed(reason),
        ) => Ok(ReviewCiRetryStep::Hold(reason)),
        Ok(CiRerunRecovery::ReservedWaiting(_)) => Ok(ReviewCiRetryStep::PollAgain),
        Ok(CiRerunRecovery::NotEligible | CiRerunRecovery::Waiting(_)) => {
            Ok(ReviewCiRetryStep::Observe)
        }
        Err(error) => {
            if let Some(deferred) = diagnostic
                .as_ref()
                .and_then(|diagnostic| diagnostic.throttled_log_read(&error))
            {
                let wait_ms =
                    defer_throttled_read(host, &auto_fix, pr, &deferred, Some(deadline_ms), false)?;
                fixed_wait(Duration::from_millis(wait_ms));
                Ok(ReviewCiRetryStep::PollAgain)
            } else {
                // Observation keeps its existing inconclusive/read-gap report;
                // an unavailable retry plan grants no mutation authority.
                tracing::debug!(%error, "review CI retry evidence unavailable");
                Ok(ReviewCiRetryStep::Observe)
            }
        }
    }
}
