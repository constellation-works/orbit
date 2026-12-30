//! Local batch delivery owns eligibility, attribution and the step answer.

use orbit_common::OrbitError;
use orbit_types::task::{Task, requires_security_state_review};
use orbit_types::workflow::EngineDeterministicAction;
use orbit_types::workflow::automation::DirectLandingRequest;
use serde_json::{Value, json};

use super::merge::tagged_candidate_requires_pr_review;
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle};
use crate::executor::automation::input::canonicalize_existing_dir;
use crate::executor::automation::merge_clearance::clear_merge;
use crate::executor::automation::vcs::commit::handoff::executing_git_run;
use crate::executor::automation::vcs::worktree::{
    Batch, BatchResult, MergeGate, integration_grant, integration_time_budget, require_run_id,
};

/// Take back the intent of a landing that was refused before its branch moved.
/// The refusal stands even when the store cannot withdraw it: only an intent
/// whose commits reach the branch ever counts as a landing.
pub(super) fn withdraw_unsent_landing<H: RunLifecycle + ?Sized>(
    host: &H,
    request: &DirectLandingRequest,
) {
    if let Err(error) = host.withdraw_direct_landing_intent(request) {
        tracing::warn!(
            %error,
            run_id = %request.run_id,
            "withdrawing an unsent landing's intent failed"
        );
    }
}

pub(super) fn merge_batch_worktree_into_base<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    input: &Value,
    batch_id: &str,
    batch_tasks: &[Task],
) -> Result<Value, OrbitError> {
    let _timeout_budget = integration_time_budget(input)?;
    let run_id = require_run_id(input, "merge_batch_worktree_into_base")?;
    let held = super::merge::held_delivery_state(host, input, batch_id, batch_tasks)?;
    if held.is_some() {
        super::merge::check_standing_holds(host, batch_tasks)?;
    }
    let pin = held
        .as_ref()
        .map(|state| {
            state.pipeline["commit"]["commit_sha"]
                .as_str()
                .ok_or_else(|| OrbitError::DeliveryRefused {
                    cause: None,
                    refusal: orbit_types::workflow::DeliveryRefusal::EvidenceStale,
                    message: "the held local delivery has no commit checkpoint".into(),
                })
        })
        .transpose()?;
    let settings = host.run_settings();
    let repo_root = canonicalize_existing_dir(settings.repo_root()?, "repo_root")?;
    let env = &settings.execution.delivery;
    let batch = Batch::open(env, repo_root, batch_id, input)?;
    let executing = executing_git_run(host, input)?;
    let integration = integration_grant(
        host,
        env,
        EngineDeterministicAction::GitMerge,
        executing.as_deref(),
    )?;
    let task_ids: Vec<_> = batch_tasks.iter().map(|task| task.id.clone()).collect();
    let request = |before, after| DirectLandingRequest {
        run_id: run_id.into(),
        branch: batch.base.clone(),
        before_commit: before,
        after_commit: after,
        task_ids: vec![],
        handoff_id: None,
    };
    let BatchResult { before, after } = if batch_tasks
        .iter()
        .any(|task| requires_security_state_review(&task.tags))
    {
        batch
            .verify_contained(&integration)?
            .ok_or_else(tagged_candidate_requires_pr_review)?
    } else {
        batch.integrate(
            &integration,
            &MergeGate {
                pin,
                record_intent: &|before, after| {
                    host.record_direct_landing_intent(&request(before, after))
                },
                clear: &|| {
                    if let Some(head) = pin {
                        super::merge::recheck_held_delivery(
                            host,
                            batch_id,
                            batch_tasks,
                            head,
                            EngineDeterministicAction::GitMerge,
                        )?;
                    }
                    clear_merge(host, &task_ids)
                },
                withdraw_intent: &|before, after| {
                    withdraw_unsent_landing(host, &request(before, after));
                },
            },
        )?
    };
    // A moved branch is a fact even if recording its diff stats fails.
    if before != after
        && let Err(error) = host.record_direct_landing(&request(before.clone(), after.clone()))
    {
        tracing::warn!(%error, run_id, "recording the local landing's diff stats failed");
    }

    let mut output = json!({
        "merged": before != after,
        "already_contained": before == after,
        "completion_held": false,
        "base": batch.base,
        "base_commit": after,
        "workspace_path": batch.workspace_path.to_string_lossy().to_string(),
        "workspace_branch": batch.workspace_branch,
    });
    if before != after {
        output["landed_commit"] = json!(after);
    }
    Ok(output)
}
