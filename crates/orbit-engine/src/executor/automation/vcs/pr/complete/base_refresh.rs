//! Preparing, validating and publishing a green-base merge during PR completion.

use std::path::Path;

use orbit_common::OrbitError;
use serde_json::{Value, json};

use crate::context::{
    HostEnvironment, Recovery, ReviewGate, RunLifecycle, RuntimeHostProcessEnvironment,
};
use crate::executor::automation::vcs::candidate_validate::candidate_validate;
use crate::executor::automation::vcs::claim::{
    SKIPPED_NO_REQUIRED_COMMANDS, require_clean_checkout,
};
use crate::executor::automation::vcs::freshness::{commit_sha, remote_branch_sha};
use crate::executor::automation::vcs::git::{git_output, git_run, git_success, is_ancestor};
use crate::executor::automation::vcs::pr::answers::{read_pr_status, read_pr_status_before};
use crate::executor::automation::vcs::pr::auto_fix::stopped;
use crate::executor::automation::vcs::pr_answers::DeliveryPin;
use crate::executor::automation::vcs::push::push_batch_changes;

use super::mutation::record_completion_mutation;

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

impl RefreshContext<'_> {
    pub(super) fn review_checkpoint(&self, head: &str) -> Value {
        json!({
            "head": self.source_branch,
            "head_sha": head,
            "head_sha_before": self.previous_head,
            "remote_sha_before": self.previous_head,
            "base": self.base_branch,
            "base_ref": self.base_ref,
            "base_sha": self.base_head,
            "rewritten": false,
            "auto_fix": true,
        })
    }
}

pub(super) enum BaseRefresh {
    AlreadyUpToDate,
    Conflicting,
    Validated(String),
}

/// Confirm the prepared head has exactly the two parents and tree we checked.
fn verify_refresh(
    env: &orbit_common::Env,
    refresh: &RefreshContext<'_>,
    refreshed_head: &str,
    merged_tree: &str,
) -> Result<(), OrbitError> {
    let workspace = Path::new(refresh.workspace_path);
    let parents = git_output(
        env,
        workspace,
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
    let tree = git_output(
        env,
        workspace,
        &["rev-parse", &format!("{refreshed_head}^{{tree}}")],
    )?;
    if tree != merged_tree {
        return Err(stopped(
            refresh.pr_number,
            "the refreshed head does not have the verified merge tree",
        ));
    }
    Ok(())
}

/// Require validation on the exact refreshed candidate and diagnosed base.
fn validate_refreshed_candidate<H>(
    host: &H,
    env: &orbit_common::Env,
    input: &Value,
    refresh: &RefreshContext<'_>,
    refreshed_head: &str,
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
    if commit_sha(env, workspace, refresh.base_ref)? != refresh.base_head {
        return Err(stopped(
            refresh.pr_number,
            "the base advanced after the diagnosed green checks; retry on its current head",
        ));
    }
    let validation = candidate_validate(
        host,
        &json!({
            "job_run_id": input.get("job_run_id").cloned().unwrap_or_default(),
            "completed_task_ids": input.get("completed_task_ids").cloned().unwrap_or_default(),
            "workspace_path": refresh.workspace_path,
            "base_sha": refresh.base_head,
            "base_ref": refresh.base_ref,
        }),
    )?;
    if validation["tested_head"].as_str() != Some(refreshed_head)
        && validation["decision"] != SKIPPED_NO_REQUIRED_COMMANDS
    {
        return Err(stopped(
            refresh.pr_number,
            "validation ran on a different refreshed head",
        ));
    }
    require_clean_checkout(
        env,
        workspace,
        refresh.source_branch,
        refreshed_head,
        "the refreshed candidate",
    )
}

/// Prepare and validate the merge locally. Conflicts go to ordinary recovery.
pub(super) fn merge_refreshed_candidate<H>(
    host: &H,
    env: &orbit_common::Env,
    input: &Value,
    refresh: &RefreshContext<'_>,
) -> Result<BaseRefresh, OrbitError>
where
    H: RunLifecycle
        + ReviewGate
        + HostEnvironment
        + Recovery
        + RuntimeHostProcessEnvironment
        + ?Sized,
{
    let workspace = Path::new(refresh.workspace_path);
    require_clean_checkout(
        env,
        workspace,
        refresh.source_branch,
        refresh.previous_head,
        "the candidate checkout",
    )?;
    if is_ancestor(env, workspace, refresh.base_head, refresh.previous_head)? {
        return Ok(BaseRefresh::AlreadyUpToDate);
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
            return Ok(BaseRefresh::Conflicting);
        }
        return Err(stopped(
            refresh.pr_number,
            &format!("cannot check the base merge: {}", merge.stderr),
        ));
    }
    let tree = merge.stdout.split('\0').next().unwrap_or_default().trim();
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
            return Ok(BaseRefresh::Conflicting);
        }
        return Err(stopped(
            refresh.pr_number,
            &format!("cannot merge the diagnosed base: {}", merged.stderr),
        ));
    }
    let refreshed_head = git_output(env, workspace, &["rev-parse", "HEAD"])?;
    verify_refresh(env, refresh, &refreshed_head, tree)?;
    validate_refreshed_candidate(host, env, input, refresh, &refreshed_head)?;
    Ok(BaseRefresh::Validated(refreshed_head))
}

/// Publish the exact validated merge after rechecking the PR and its base.
pub(super) fn publish_refreshed_candidate<H>(
    host: &H,
    env: &orbit_common::Env,
    input: &Value,
    refresh: &RefreshContext<'_>,
    refreshed_head: &str,
    deadline_ms: Option<u64>,
) -> Result<(), OrbitError>
where
    H: RunLifecycle + ReviewGate + HostEnvironment + RuntimeHostProcessEnvironment + ?Sized,
{
    let workspace = Path::new(refresh.workspace_path);
    let number = refresh
        .pr_number
        .parse::<u64>()
        .map_err(|_| stopped(refresh.pr_number, "invalid pull request number"))?;
    let status = match deadline_ms {
        Some(deadline) => read_pr_status_before(host, workspace, refresh.pr_number, deadline),
        None => read_pr_status(host, workspace, refresh.pr_number),
    }?;
    if status.state.as_deref() != Some("OPEN") || status.number != Some(number) {
        return Err(stopped(
            refresh.pr_number,
            "the pull request is no longer the same open delivery",
        ));
    }
    DeliveryPin::pinned(
        refresh.source_branch,
        refresh.base_branch,
        refresh.previous_head,
    )
    .ensure_pinned_candidate(&status, refresh.pr_number)?;
    if remote_branch_sha(env, workspace, refresh.base_branch)?.as_deref() != Some(refresh.base_head)
    {
        return Err(stopped(
            refresh.pr_number,
            "the base advanced after the diagnosed green checks; retry on its current head",
        ));
    }
    push_batch_changes(
        host,
        &json!({
            "job_run_id": input["job_run_id"],
            "completed_task_ids": input["completed_task_ids"],
            "workspace_path": refresh.workspace_path,
            "branch": refresh.source_branch,
            "expected_local_sha": refreshed_head,
            "lease_remote_sha": refresh.previous_head,
        }),
    )?;
    Ok(())
}
