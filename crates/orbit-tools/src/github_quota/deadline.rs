//! Deadline-bounded GitHub calls share one budget across admission and retry.

use orbit_common::{EnvSnapshot, OrbitError};
use orbit_exec::{ExecRequest, ExecutionResult, NoSandbox, run_process};
use std::time::Instant;

use super::GithubCaller;
use super::admission::{
    admit_gh_request_for_deadline, observe_gh_result_by_deadline, remaining_deadline_ms,
    run_bound_retry_by_deadline, tighten_deadline,
};
use crate::github_auth::retry_rejected_by_deadline;

/// Admit and run one unbound `gh` request. The caller starts the timer before
/// building the request and checks its own remaining budget after admission.
/// A credential refresh and its replacement attempt share that deadline.
pub fn run_gh_request_within(
    env: &EnvSnapshot,
    caller: GithubCaller,
    unbound: &ExecRequest,
    admit_started: Instant,
    timeout_ms: u64,
    remaining_after_admission: impl FnOnce(u64) -> Result<u64, OrbitError>,
) -> Result<ExecutionResult, OrbitError> {
    let admission = admit_gh_request_for_deadline(env, caller, unbound);
    let admit_elapsed_ms = u64::try_from(admit_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    // A refusal the guard counted is returned as decided, so the outcome
    // matches the host record. Binding or admission that ended on the spent
    // budget was not counted: it is the caller's expiry, whatever whole
    // milliseconds the caller's own clock measured.
    let (mut request, deadline, remaining_ms) = match admission {
        Ok((bound, deadline)) => (
            bound,
            deadline,
            remaining_after_admission(admit_elapsed_ms)?,
        ),
        Err(timed_out @ OrbitError::ProcessTimeout { .. }) => {
            remaining_after_admission(admit_elapsed_ms.max(timeout_ms))?;
            return Err(timed_out);
        }
        Err(refusal) => return Err(refusal),
    };
    let effective_deadline = tighten_deadline(deadline, remaining_ms);
    request.timeout_ms = Some(remaining_ms);
    let result = run_process(env, &request, &NoSandbox)?;
    observe_gh_result_by_deadline(env, &request, &result, effective_deadline);
    let retry = match retry_rejected_by_deadline(env, &request, &result, effective_deadline) {
        Ok(retry) => retry,
        Err(OrbitError::ProcessTimeout { .. }) => {
            return Ok(timed_out_during_auth(admit_started));
        }
        Err(error) => return Err(error),
    };
    if let Some(mut retry) = retry {
        let retry_ms = effective_deadline
            .map(remaining_deadline_ms)
            .unwrap_or(remaining_ms);
        if effective_deadline.is_some() && retry_ms == 0 {
            return Ok(timed_out_during_auth(admit_started));
        }
        retry.timeout_ms = Some(retry_ms);
        return run_bound_retry_by_deadline(env, caller, &retry, admit_started, effective_deadline);
    }
    Ok(result)
}

fn timed_out_during_auth(started: Instant) -> ExecutionResult {
    ExecutionResult {
        success: false,
        timed_out: true,
        stdout: String::new(),
        stderr: "process timed out during GitHub App authentication".to_string(),
        exit_code: None,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        output: None,
    }
}
