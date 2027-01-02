//! Deadline-bounded GitHub calls share one budget across admission and retry.

use orbit_common::{Env, OrbitError};
use orbit_exec::{ExecRequest, ExecutionResult};
use std::time::Instant;

use super::GithubCaller;
use super::admission::{
    admit_gh_request_for_deadline, elapsed_millis, run_admitted, tighten_deadline,
};

/// Admit and run one unbound `gh` request. The caller starts the timer before
/// building the request and checks its own remaining budget after admission.
/// A credential refresh and its replacement attempt share that deadline.
pub fn run_gh_request_within(
    env: &Env,
    caller: GithubCaller,
    unbound: &ExecRequest,
    admit_started: Instant,
    timeout_ms: u64,
    remaining_after_admission: impl FnOnce(u64) -> Result<u64, OrbitError>,
) -> Result<ExecutionResult, OrbitError> {
    let admission = admit_gh_request_for_deadline(env, caller, unbound);
    let admit_elapsed_ms = elapsed_millis(admit_started);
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
    request.timeout_ms = Some(remaining_ms);
    let deadline = tighten_deadline(deadline, remaining_ms);
    run_admitted(
        env,
        caller,
        &request,
        admit_started,
        deadline,
        "process timed out during GitHub App authentication",
    )
}
