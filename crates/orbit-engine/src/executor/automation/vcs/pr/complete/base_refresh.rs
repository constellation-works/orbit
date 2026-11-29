//! Validating and adopting a green-base merge during PR completion.

use std::path::Path;

use orbit_common::OrbitError;
use serde_json::{Value, json};

use crate::context::{
    HostEnvironment, Recovery, ReviewGate, RunLifecycle, RuntimeHostProcessEnvironment,
};
use crate::executor::automation::vcs::git::{git_output, git_run, git_success};

use super::mutation::record_completion_mutation;
use crate::executor::automation::vcs::pr::auto_fix::stopped;

/// The pinned identities and refs for one base refresh.
pub(super) struct RefreshContext<'a> {
    pub(super) workspace_path: &'a str,
    pub(super) pr_number: &'a str,
    pub(super) source_branch: &'a str,
    pub(super) base_branch: &'a str,
    pub(super) base_ref: &'a str,
    pub(super) previous_head: &'a str,
    pub(super) base_head: &'a str,
}

/// Confirm the forge's refreshed head is exactly a clean merge of the
/// diagnosed base onto the failed candidate.
pub(super) fn verify_refresh_parents(
    env: &orbit_common::Env,
    refresh: &RefreshContext<'_>,
    refreshed_head: &str,
) -> Result<(), OrbitError> {
    let parents = git_output(
        env,
        Path::new(refresh.workspace_path),
        &["rev-list", "--parents", "-n", "1", refreshed_head],
    )
    .map_err(|error| stopped(refresh.pr_number, &error.to_string()))?;
    let mut commits = parents.split_whitespace();
    if commits.next() != Some(refreshed_head)
        || commits.next() != Some(refresh.previous_head)
        || commits.next() != Some(refresh.base_head)
        || commits.next().is_some()
    {
        return Err(stopped(
            refresh.pr_number,
            "the refreshed head does not merge the diagnosed base",
        ));
    }
    Ok(())
}

/// Require validation on the exact refreshed candidate and diagnosed base.
pub(super) fn validate_refreshed_candidate<H>(
    host: &H,
    env: &orbit_common::Env,
    input: &Value,
    refresh: &RefreshContext<'_>,
) -> Result<(), OrbitError>
where
    H: RunLifecycle
        + ReviewGate
        + HostEnvironment
        + Recovery
        + RuntimeHostProcessEnvironment
        + ?Sized,
{
    let workspace = Path::new(refresh.workspace_path);
    let observed_base = git_output(
        env,
        workspace,
        &[
            "rev-parse",
            "--verify",
            &format!("{}^{{commit}}", refresh.base_ref),
        ],
    )?;
    if observed_base != refresh.base_head {
        return Err(stopped(
            refresh.pr_number,
            "the base advanced after the diagnosed green checks; retry on its current head",
        ));
    }
    crate::executor::automation::vcs::candidate_validate::candidate_validate(
        host,
        &json!({
            "job_run_id": input.get("job_run_id").cloned().unwrap_or_default(),
            "completed_task_ids": input.get("completed_task_ids").cloned().unwrap_or_default(),
            "workspace_path": refresh.workspace_path,
            "base_sha": refresh.base_head,
            "base_ref": refresh.base_ref,
        }),
    )?;
    Ok(())
}

/// Merge the diagnosed green base locally when the candidate needs a fresh
/// review. A conflict returns `None` for the ordinary conflict recovery path.
pub(super) fn merge_refreshed_candidate_for_review<H>(
    host: &H,
    env: &orbit_common::Env,
    input: &Value,
    refresh: &RefreshContext<'_>,
) -> Result<Option<Value>, OrbitError>
where
    H: RunLifecycle
        + ReviewGate
        + HostEnvironment
        + Recovery
        + RuntimeHostProcessEnvironment
        + ?Sized,
{
    let workspace = Path::new(refresh.workspace_path);
    let current_branch = git_output(
        env,
        workspace,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    )?;
    let current_head = git_output(env, workspace, &["rev-parse", "HEAD"])?;
    let status = git_output(
        env,
        workspace,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    )?;
    if current_branch != refresh.source_branch
        || current_head != refresh.previous_head
        || !status.is_empty()
    {
        return Err(stopped(
            refresh.pr_number,
            "the reviewed candidate checkout moved or has changes; it was left untouched",
        ));
    }
    let merge = git_run(
        env,
        workspace,
        &[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "-z",
            "--no-messages",
            refresh.previous_head,
            refresh.base_head,
        ],
    )
    .map_err(|error| stopped(refresh.pr_number, &error.to_string()))?;
    if !merge.success {
        if merge.exit_code == Some(1) {
            return Ok(None);
        }
        return Err(stopped(
            refresh.pr_number,
            &format!("cannot check the base merge: {}", merge.stderr),
        ));
    }
    record_completion_mutation(host, input, "base_refresh_merge")?;
    let merged = git_run(
        env,
        workspace,
        &["merge", "--no-ff", "--no-edit", refresh.base_head],
    )
    .map_err(|error| stopped(refresh.pr_number, &error.to_string()))?;
    if !merged.success {
        if merged.exit_code == Some(1) {
            git_success(env, workspace, &["merge", "--abort"]).map_err(|error| {
                stopped(
                    refresh.pr_number,
                    &format!("cannot abort the conflicted base merge: {error}"),
                )
            })?;
            return Ok(None);
        }
        return Err(stopped(
            refresh.pr_number,
            &format!("cannot merge the diagnosed base: {}", merged.stderr),
        ));
    }
    let refreshed_head = git_output(env, workspace, &["rev-parse", "HEAD"])?;
    let number = refresh
        .pr_number
        .parse::<u64>()
        .map_err(|_| stopped(refresh.pr_number, "invalid pull request number"))?;
    crate::executor::automation::vcs::checks::verify_refreshed_head_from_base(
        env,
        workspace,
        refresh.previous_head,
        &refreshed_head,
        refresh.base_branch,
        Some(refresh.source_branch),
        Some(number),
    )
    .map_err(|why| stopped(refresh.pr_number, &why))?;
    verify_refresh_parents(env, refresh, &refreshed_head)?;
    validate_refreshed_candidate(host, env, input, refresh)?;
    Ok(Some(json!({
        "head": refresh.source_branch,
        "head_sha": refreshed_head,
        "head_sha_before": refresh.previous_head,
        "remote_sha_before": refresh.previous_head,
        "base": refresh.base_branch,
        "base_ref": refresh.base_ref,
        "base_sha": refresh.base_head,
        "rewritten": false,
        "auto_fix": true,
    })))
}

/// Advance the assigned checkout after the forge refreshes its PR branch.
/// The API update moves only the remote branch; completion needs that exact
/// verified head in its task worktree for later validation and repair steps.
pub(super) fn adopt_refreshed_checkout(
    env: &orbit_common::Env,
    refresh: &RefreshContext<'_>,
    refreshed_head: &str,
) -> Result<(), OrbitError> {
    let workspace = Path::new(refresh.workspace_path);
    let current_branch = git_output(
        env,
        workspace,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    )
    .map_err(|error| {
        stopped(
            refresh.pr_number,
            &format!("cannot read the checkout branch: {error}"),
        )
    })?;
    if current_branch != refresh.source_branch {
        return Err(stopped(
            refresh.pr_number,
            &format!(
                "the refreshed pull request branch is not checked out locally ({current_branch})"
            ),
        ));
    }
    let current_head = git_output(env, workspace, &["rev-parse", "HEAD"]).map_err(|error| {
        stopped(
            refresh.pr_number,
            &format!("cannot read the checkout head: {error}"),
        )
    })?;
    let status = git_output(
        env,
        workspace,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    )
    .map_err(|error| {
        stopped(
            refresh.pr_number,
            &format!("cannot read checkout changes: {error}"),
        )
    })?;
    if !status.is_empty() {
        return Err(stopped(
            refresh.pr_number,
            "the local pull request checkout has changes; it was left untouched",
        ));
    }
    if current_head == refreshed_head {
        return Ok(());
    }
    if current_head != refresh.previous_head {
        return Err(stopped(
            refresh.pr_number,
            &format!(
                "the local pull request head moved from {} to {current_head}",
                refresh.previous_head
            ),
        ));
    }
    git_success(
        env,
        workspace,
        &["merge", "--ff-only", "--no-edit", refreshed_head],
    )
    .map_err(|error| {
        stopped(
            refresh.pr_number,
            &format!("cannot advance the checkout to its refreshed head: {error}"),
        )
    })?;
    let adopted = git_output(env, workspace, &["rev-parse", "HEAD"]).map_err(|error| {
        stopped(
            refresh.pr_number,
            &format!("cannot verify the refreshed checkout head: {error}"),
        )
    })?;
    if adopted != refreshed_head {
        return Err(stopped(
            refresh.pr_number,
            "the local checkout did not advance to the refreshed pull request head",
        ));
    }
    Ok(())
}
