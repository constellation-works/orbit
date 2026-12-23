use orbit_common::OrbitError;
use orbit_types::workflow::EngineDeterministicAction;
use serde_json::Value;
use std::path::Path;

use super::merge::{checkout_holding_branch, ensure_base_checkout_ready};
use crate::context::{HostEnvironment, VcsEnvironment};
use crate::executor::automation::vcs::git::{
    GitTimeoutBudget, GitTimeoutBudgetGuard, Integration, git_failure_error, git_timeout_error,
    merge_in_progress,
};

/// Apply the Git time limits `input` sets until the returned guard is dropped.
pub(in crate::executor::automation::vcs) fn integration_time_budget(
    input: &Value,
) -> Result<GitTimeoutBudgetGuard, OrbitError> {
    GitTimeoutBudget::from_input(input).map(GitTimeoutBudgetGuard::install)
}

/// Ask the host for the grant that lets `action` move the local base on behalf
/// of `run_id`. The host refuses a run that may not write.
pub(in crate::executor::automation::vcs) fn integration_grant<'a, H: HostEnvironment + ?Sized>(
    host: &'a H,
    process_env: &'a dyn VcsEnvironment,
    action: EngineDeterministicAction,
    run_id: Option<&str>,
) -> Result<Integration<'a>, OrbitError> {
    Integration::bind(host, process_env, action, run_id)
}

/// Merge the commit a moved remote published on `base` into the local `base`
/// branch, in the checkout that holds it.
///
/// The merge only ever adds history: local commits (and the merge shas the
/// run recorded for its tasks) keep their ids and stay reachable from the new
/// tip, which is what lets a local delivery publish after the remote moved
/// without rewriting anything. When the local base is already an ancestor of
/// the remote commit the merge is a plain fast-forward. On failure, abort any
/// in-progress merge and report any recovery error with the original failure.
pub(in crate::executor::automation::vcs) fn merge_remote_head_into_base(
    integration: &Integration<'_>,
    repo_root: &Path,
    base: &str,
    remote_sha: &str,
) -> Result<(), OrbitError> {
    let process_env = integration.environment();
    let holder = checkout_holding_branch(process_env, repo_root, base)?;
    let checkout = holder.clone().unwrap_or_else(|| repo_root.to_path_buf());
    if holder.is_none() {
        // Refuse a dirty checkout before switching it onto `base`: checkout
        // would carry the edits along and strand it on the wrong branch.
        ensure_base_checkout_ready(process_env, &checkout, None)?;
        integration.checkout(&checkout, base, None)?;
    }
    ensure_base_checkout_ready(process_env, &checkout, Some(remote_sha))?;
    let message = format!(
        "Merge remote '{base}' at {remote_sha} into local '{base}'\n\n\
         Integrates commits other hosts published before this host pushed its own."
    );
    let args = ["merge", "--no-edit", "-m", message.as_str(), remote_sha];
    let outcome = integration.merge_remote(&checkout, &message, remote_sha)?;
    if outcome.success && !outcome.timed_out {
        return Ok(());
    }
    let failure = if outcome.timed_out {
        git_timeout_error(&checkout, &args, outcome.timeout_ms, &outcome.stderr)
    } else {
        let cause = git_failure_error(&checkout, &args, outcome.exit_code, &outcome.stderr);
        OrbitError::Execution(format!(
            "push_integration_failed: could not merge remote '{base}' ({remote_sha}) into the local \
             base, so it is not published and the delivery stays in review: {cause}"
        ))
    };
    Err(match merge_in_progress(process_env, &checkout) {
        Ok(false) => failure,
        Ok(true) => match integration.abort_merge(&checkout) {
            Ok(()) => failure,
            Err(abort) => failure.with_message_suffix(&format!(
                ". Failed to abort the merge: {abort}. Inspect '{}' before retrying.",
                checkout.display()
            )),
        },
        Err(state_error) => failure.with_message_suffix(&format!(
            ". Failed to inspect merge state before aborting: {state_error}. Inspect '{}' before retrying.",
            checkout.display()
        )),
    })
}
