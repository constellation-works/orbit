pub(crate) mod ci;
mod dependabot;
mod github_host;
mod input;
pub(crate) mod merge_clearance;
mod read_throttle;
pub(crate) mod review;
mod shell;
mod task_update;
pub(crate) mod vcs;

use orbit_common::OrbitError;
use orbit_types::workflow::{DeterministicAction, EngineDeterministicAction};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;

use crate::context::RuntimeHost;

pub(crate) use shell::dispatch_local_shell;

#[cfg(feature = "test-support")]
pub use ci::collect_ci_evidence;
#[cfg(feature = "test-support")]
pub use shell::local_shell;
#[cfg(feature = "test-support")]
pub use task_update::task_complete;
#[cfg(feature = "test-support")]
pub use vcs::{
    git_commit, handoff_land, prepare_landing_push_completion_hold_for_head, push_batch_changes,
    push_batch_changes_with_prepare,
};

#[derive(Debug, Clone, Default)]
pub struct StateExecutionContext {
    pub run_id: Option<String>,
    pub step_index: Option<u32>,
    pub state_dir: Option<PathBuf>,
    pub agent: Option<String>,
    pub model: Option<String>,
    /// Name of the dispatching activity's `fsProfile`. Actions that spawn a
    /// subprocess resolve the executor sandbox against it, so a shell step is
    /// confined by the same filesystem policy as the activity that ran it
    /// [ORB-11294]. `None` means the caller supplied no profile and the host's
    /// default applies.
    pub fs_profile: Option<String>,
}

pub fn execute_action<H: RuntimeHost + ?Sized>(
    host: &H,
    action: &str,
    config: &Value,
    input: &Value,
    _debug: bool,
    _steps_outputs: &HashMap<String, Value>,
    state_context: Option<&StateExecutionContext>,
) -> Result<Value, OrbitError> {
    let Some(DeterministicAction::Engine(action)) = DeterministicAction::parse(action) else {
        return Err(OrbitError::InvalidInput(format!(
            "unsupported automation action '{action}'"
        )));
    };
    execute_engine_action(host, action, config, input, state_context, None)
}

pub(crate) fn execute_engine_action<H: RuntimeHost + ?Sized>(
    host: &H,
    action: EngineDeterministicAction,
    config: &Value,
    input: &Value,
    state_context: Option<&StateExecutionContext>,
    followup: Option<&dyn Fn(Value) -> Option<Value>>,
) -> Result<Value, OrbitError> {
    match action {
        // ---- retained internal actions ----
        EngineDeterministicAction::UpdateTask => {
            task_update::update_task(host, input, state_context)
        }
        EngineDeterministicAction::TaskComplete => task_update::task_complete(host, input),

        // ---- generic built-in actions ----
        EngineDeterministicAction::ClaimCandidateCarry => vcs::claim_candidate_carry(host, input),
        EngineDeterministicAction::ClaimHandoff => vcs::claim_handoff(host, input),
        EngineDeterministicAction::ClaimValidate => vcs::claim_validate(host, input),
        EngineDeterministicAction::CandidateResume => vcs::candidate_resume(host, input),
        EngineDeterministicAction::CandidateValidate => vcs::candidate_validate(host, input),
        EngineDeterministicAction::CollectCiEvidence => ci::collect_ci_evidence(host, input),
        EngineDeterministicAction::CollectDependabotAlerts => {
            dependabot::collect_dependabot_alerts(host, input)
        }
        EngineDeterministicAction::GitCommit => vcs::git_commit(host, input),
        EngineDeterministicAction::GitRebase => vcs::rebase_pr_branch(host, input),
        EngineDeterministicAction::LocalShell => {
            shell::local_shell(host, config, input, state_context)
        }
        EngineDeterministicAction::PrFailureHandoff => vcs::pr_failure_handoff(host, input),
        EngineDeterministicAction::GitPush => {
            let prepare = |pinned_sha: &str| {
                vcs::prepare_landing_push_completion_hold_for_head(host, input, pinned_sha)
            };
            let output = vcs::push_batch_changes_with_prepare(host, input, Some(&prepare))?;
            vcs::reassess_landing_push_completion_hold(host, input, &output)?;
            Ok(output)
        }
        EngineDeterministicAction::GitMerge => vcs::git_merge(host, input),
        EngineDeterministicAction::WorktreeSetup => vcs::setup_worktree(host, input),
        EngineDeterministicAction::WorktreeGc => {
            let older_than = match input.get("older_than_hours") {
                None => None,
                Some(Value::Null) => None,
                Some(val) => {
                    let hours = hours_input("older_than_hours", val)?;
                    let duration = i64::try_from(hours)
                        .ok()
                        .and_then(chrono::Duration::try_hours)
                        .ok_or_else(|| {
                            OrbitError::InvalidInput("older_than_hours is too large".to_string())
                        })?;
                    Some(
                        chrono::Utc::now()
                            .checked_sub_signed(duration)
                            .ok_or_else(|| {
                                OrbitError::InvalidInput(
                                    "older_than_hours is too large".to_string(),
                                )
                            })?,
                    )
                }
            };
            let target_run_id = match input.get("target_run_id") {
                None | Some(Value::Null) => None,
                Some(val) => Some(val.as_str().map(ToOwned::to_owned).ok_or_else(|| {
                    OrbitError::InvalidInput("target_run_id must be a string".to_string())
                })?),
            };
            // The scratch window is validated before anything is deleted. A
            // sweep scoped to one run leaves the shared scratch alone.
            let scratch_retention_hours = match input.get("scratch_older_than_hours") {
                None | Some(Value::Null) => None,
                Some(_) if target_run_id.is_some() => None,
                Some(val) => Some(hours_input("scratch_older_than_hours", val)?),
            };
            // [ORB-16385] Parked tasks age from their status change, by
            // the host's configured window; an unrepresentable window keeps
            // every parked worktree rather than failing the sweep.
            let run_settings = host.run_settings();
            let parked_older_than = run_settings
                .worktree_parked_reclaim_after_hours
                .and_then(|hours| i64::try_from(hours).ok())
                .and_then(chrono::Duration::try_hours)
                .and_then(|age| chrono::Utc::now().checked_sub_signed(age));
            let runs = host.list_job_runs_for_gc()?;
            let repo_root = run_settings.repo_root()?.to_owned();
            let result = vcs::collect_worktrees(
                std::path::Path::new(&repo_root),
                &runs,
                host,
                &vcs::WorktreeGcOptions {
                    delete: true,
                    // [ORB-11998] Read the activity's own `target_run_id`
                    // field, not the engine-injected `run_id` (every step's
                    // own dispatching run id — see `inject_run_id` in
                    // `activity_job::dispatcher`). Reading `run_id` here
                    // would scope every real job/routine dispatch to itself,
                    // a run with no worktree of its own, and silently reap
                    // nothing on every invocation.
                    run_id: target_run_id,
                    older_than,
                    estimate_bytes: false,
                    target_only: false,
                    reclaim_patterns: Some(run_settings.worktree_reclaim_patterns.clone()),
                    reclaim_kept: true,
                    // [ORB-15613] A settled run's dirty worktree goes once its
                    // candidate is recoverable; it no longer leaks for good.
                    rescue_dirty: true,
                    parked_older_than,
                },
            )?;
            let mut output = serde_json::to_value(result).map_err(|error| {
                OrbitError::Execution(format!("failed to serialize worktree GC result: {error}"))
            })?;
            if let Some(hours) = scratch_retention_hours {
                // A scratch failure must not discard the worktree figures the
                // sweep above already reclaimed; report it beside them.
                let scratch = match host.gc_scratch(hours) {
                    Ok(report) => serde_json::to_value(report).map_err(|error| {
                        OrbitError::Execution(format!(
                            "failed to serialize scratch GC report: {error}"
                        ))
                    })?,
                    Err(error) => {
                        tracing::warn!(%error, "workspace scratch GC failed");
                        json!({ "error": error.to_string() })
                    }
                };
                if let Some(object) = output.as_object_mut() {
                    object.insert("scratch".to_string(), scratch);
                }
            }
            Ok(output)
        }
        EngineDeterministicAction::PrOpen => vcs::pr_open(host, input, followup),
        EngineDeterministicAction::PrPrepare => vcs::prepare_pr_handoff(host, input),
        EngineDeterministicAction::PrPromote => vcs::pr_promote(host, input),
        EngineDeterministicAction::HandoffLand => vcs::handoff_land(host, input),
        EngineDeterministicAction::PrChecksWatch => vcs::pr_checks_watch(host, input),
        EngineDeterministicAction::PrComplete => vcs::pr_complete(host, input),
    }
}

/// A non-negative whole number of hours from an activity input field.
fn hours_input(field: &str, value: &Value) -> Result<u64, OrbitError> {
    match value.as_u64() {
        Some(hours) if i64::try_from(hours).is_ok() => Ok(hours),
        Some(_) => Err(OrbitError::InvalidInput(format!("{field} is too large"))),
        None if value.as_i64().is_some() => Err(OrbitError::InvalidInput(format!(
            "{field} must be non-negative"
        ))),
        None => Err(OrbitError::InvalidInput(format!(
            "{field} must be a non-negative integer"
        ))),
    }
}

#[cfg(test)]
mod tests;
