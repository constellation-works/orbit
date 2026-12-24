//! The read-only checkpoint a PR handoff records before any rewrite.

use orbit_common::OrbitError;
use serde_json::{Value, json};

use crate::context::RuntimeHostRunSettings;
use crate::context::{Recovery, ReviewGate, RunLifecycle, VcsEnvironment};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::candidate::freshness::checkpoint::recovery_run_id;
use crate::executor::automation::vcs::candidate::freshness::divergence::{
    branch_freshness_against_ref, remote_branch_sha,
};
use crate::executor::automation::vcs::candidate::freshness::preparation;
use crate::executor::automation::vcs::commit::handoff::{
    FailedHandoffPhase, HandoffContext, load_handoff_context, record_failed_handoff,
};
use crate::executor::automation::vcs::git::{
    base_sync_mode_from_input, commit_sha, git_output, resolve_worktree_start_point,
};

pub(in crate::executor::automation) fn prepare_pr_handoff<
    H: RunLifecycle + ReviewGate + Recovery + RuntimeHostRunSettings + ?Sized,
>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError> {
    let context = load_handoff_context(host, input, "pr_prepare")?;
    if input
        .get("authenticate_preparation")
        .and_then(Value::as_bool)
        == Some(true)
    {
        preparation::validate_owner(host, recovery_run_id(input, &context), &context)?;
    }
    match prepare_pr_handoff_inner(&host.run_settings().execution.delivery, input, &context) {
        Ok(mut output) => {
            if input
                .get("authenticate_preparation")
                .and_then(Value::as_bool)
                == Some(true)
            {
                output["preparation"] =
                    preparation::certify_preparation(host, input, &context, output.clone())?;
            }
            Ok(output)
        }
        Err(failure) => {
            let (phase, error) = *failure;
            record_failed_handoff(host, &context, input, phase, &error)?;
            Err(error)
        }
    }
}

pub(in crate::executor::automation::vcs::candidate::freshness) fn prepare_pr_handoff_inner(
    process_env: &dyn VcsEnvironment,
    input: &Value,
    context: &HandoffContext,
) -> Result<Value, Box<(FailedHandoffPhase, OrbitError)>> {
    let head = git_output(
        process_env,
        &context.workspace_path,
        &["rev-parse", "--abbrev-ref", "HEAD"],
    )
    .map_err(prepare_error)?
    .trim()
    .to_string();
    if head == "HEAD" {
        return Err(Box::new((
            FailedHandoffPhase::Prepare,
            OrbitError::Execution("pr_prepare: workspace is in detached HEAD state".to_string()),
        )));
    }
    let head_sha =
        commit_sha(process_env, &context.workspace_path, &head).map_err(prepare_error)?;
    let base = input_string_field(input, "base").unwrap_or_else(|| "main".to_string());
    let sync_mode = base_sync_mode_from_input(input).map_err(prepare_error)?;
    let base_ref =
        resolve_worktree_start_point(process_env, &context.workspace_path, &base, sync_mode)
            .map_err(prepare_error)?;
    let base_sha =
        commit_sha(process_env, &context.workspace_path, &base_ref).map_err(prepare_error)?;
    let freshness = branch_freshness_against_ref(
        process_env,
        &context.workspace_path,
        &head,
        &base_ref,
        &base_sha,
    )
    .map_err(prepare_error)?;
    if freshness.commits_ahead == 0 {
        return Err(Box::new((
            FailedHandoffPhase::EmptyBranch,
            OrbitError::Execution(format!(
                "pr_prepare: head '{head}' has 0 commits ahead of base '{base}' (base checkpoint '{base_sha}'); refusing an empty PR handoff"
            )),
        )));
    }
    let remote_sha =
        remote_branch_sha(process_env, &context.workspace_path, &head).map_err(prepare_error)?;
    let sync_required = freshness.commits_behind > 0;
    Ok(json!({
        "phase": "prepare",
        "decision": if sync_required { "rebase_required" } else { "already_fresh" },
        "head": head,
        "head_sha": head_sha,
        "base": base,
        "base_ref": base_ref,
        "base_sha": base_sha,
        "remote_sha": remote_sha,
        "commits_behind": freshness.commits_behind,
        "commits_ahead": freshness.commits_ahead,
        "sync_required": sync_required,
    }))
}

fn prepare_error(error: OrbitError) -> Box<(FailedHandoffPhase, OrbitError)> {
    Box::new((FailedHandoffPhase::Prepare, error))
}
