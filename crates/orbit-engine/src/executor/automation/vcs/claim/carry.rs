//! Carry a failed claimed leaf's candidate to a durable ref
//! [ORB-14338].
//!
//! `claim_candidate_carry` is the claimed PR leaf's terminal
//! `failure_activity`. A leaf that committed a candidate and failed before its
//! push leaves that candidate only in this host's object store, where a claim
//! on any other host cannot fetch it. The hook pushes the candidate's branch
//! tip — review fixes included — to `refs/orbit/candidates/<task>/<run>` on
//! `origin`, and its output, checkpointed on the run, tells the drain's
//! failure settlement where the candidate is: `published` (the leaf's own
//! push already put its branch tip on `origin`), `durable` (the ref it
//! pushed; with `published_sha` when the leaf had published its branch and
//! then committed past it, as a rejected before-landing review's fix does
//! [ORB-15602]),
//! `failed` (with why preservation or push did not happen), or `none` (no
//! candidate). Before the normal commit, dirty files are preserved as one
//! marked partial commit without moving the branch or changing the index or
//! files. Protected paths refuse the snapshot before any push. The hook
//! never fails the run further: every outcome is evidence for the owner,
//! which decides from it whether the task's next claim may resume the
//! candidate.

use orbit_common::OrbitError;
use orbit_common::text::floor_char_boundary;
use orbit_types::workflow::{CandidateCarry, CandidateCarryOutput};
use serde_json::{Value, json};
use std::path::Path;

use crate::context::{HostEnvironment, VcsEnvironment};
use crate::executor::automation::input::{input_string_field, required_input_string};
use crate::executor::automation::vcs::commit::commit_claimed_partial;
use crate::executor::automation::vcs::git::git_output;
use crate::executor::automation::vcs::operations::{CANDIDATE_REF_PREFIX, CANDIDATE_REF_PUSH};
use crate::executor::automation::vcs::push::ensure_origin_publishes_elsewhere;

/// Largest push diagnostic the carry output keeps.
const MAX_CARRY_REASON_BYTES: usize = 1024;

/// Make the failed leaf's unpublished candidate fetchable from
/// `origin`, and report where it is.
pub(in crate::executor::automation) fn claim_candidate_carry<H: HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError> {
    serde_json::to_value(candidate_carry(host, input)?)
        .map_err(|error| OrbitError::Execution(error.to_string()))
}

fn candidate_carry<H: HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
) -> Result<CandidateCarryOutput, OrbitError> {
    let run_id = required_input_string(input, "run_id")?;
    let step = |step: &str, field: &str| {
        input
            .get("pipeline")
            .and_then(|pipeline| pipeline.get(step))
            .and_then(|output| input_string_field(output, field))
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let task_ids = input
        .pointer("/job_input/task_ids")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    let [task_id] = task_ids.as_slice() else {
        return Ok(none("the leaf names no single task"));
    };
    // [ORB-14849] A before-landing reviewer's fix, pushed under a lease, is
    // the published head from then on.
    let pushed = |step_id: &str| Some((step(step_id, "branch")?, step(step_id, "local_sha")?));
    let workspace_path = step("worktree", "workspace_path");
    if let Some((branch, published_sha)) = pushed("landing_push").or_else(|| pushed("push")) {
        return Ok(carry_published(
            host,
            workspace_path.as_deref().map(Path::new),
            &branch,
            &published_sha,
            task_id,
            run_id,
        ));
    }
    let Some(workspace_path) = workspace_path.as_deref().map(Path::new) else {
        return Ok(none("the leaf recorded no worktree"));
    };
    // The branch the leaf synchronized, or prepared, or set up: its tip is
    // the candidate, with any review fix committed after synchronization.
    // An interrupted rebase leaves the ref at its pre-rebase commit. A leaf
    // that continued an earlier claim's branch renamed its own to it
    // [ORB-15308].
    let Some(branch) = step("sync_base", "head")
        .or_else(|| step("prepare_branch", "head"))
        .or_else(|| step("resume_candidate", "reused_branch"))
        .or_else(|| step("worktree", "head_ref"))
    else {
        return Ok(none("the leaf recorded no candidate branch"));
    };
    let Some(mut head_sha) = branch_tip(
        &host.run_settings().execution.delivery,
        workspace_path,
        &branch,
    ) else {
        return Ok(none(&format!("branch '{branch}' no longer resolves")));
    };
    let partial = step("commit", "commit_sha").is_none();
    if partial {
        let failed_step = input_string_field(input, "failed_step_id").unwrap_or_default();
        let message = format!(
            "Partial implementation candidate [{task_id}]\n\nOrbit-Partial-Candidate-Run: {run_id}\n\
             Orbit-Failed-Step: {failed_step}"
        );
        let settings = host.run_settings();
        match commit_claimed_partial(
            &settings.execution.delivery,
            workspace_path,
            &message,
            &settings.pr_config.conventions.commit_emails,
        ) {
            Ok(Some(commit)) => head_sha = commit,
            Ok(None) => return Ok(none("the leaf left no uncommitted candidate")),
            Err(error) => {
                return Ok(CandidateCarryOutput {
                    task_id: Some((*task_id).into()),
                    reason: Some(error.to_string()),
                    ..CandidateCarryOutput::new(CandidateCarry::Failed)
                });
            }
        }
    }
    let mut output = CandidateCarryOutput {
        task_id: Some((*task_id).into()),
        branch: Some(branch.clone()),
        head_sha: Some(head_sha.clone()),
        partial: partial.then_some(true),
        ..CandidateCarryOutput::new(CandidateCarry::None)
    };
    match carry_to_durable_ref(host, workspace_path, &branch, &head_sha, task_id, run_id) {
        Ok(durable_ref) => {
            output.carry = CandidateCarry::Durable;
            output.durable_ref = Some(durable_ref);
        }
        Err(reason) => {
            tracing::warn!(
                run_id,
                task_id,
                head_sha,
                error = %reason,
                "claimed candidate could not be carried to a durable ref"
            );
            output.carry = CandidateCarry::Failed;
            output.reason = Some(reason);
        }
    }
    Ok(output)
}

/// The leaf's own push put `branch` on `origin` at `published_sha`.
/// [ORB-15602] Commits it made on the branch afterwards — a before-landing
/// reviewer's fix that a rejected review never pushed — exist only on this
/// host, so a local tip past the published one is carried to the durable ref
/// and reported `durable`, naming both. A tip that is the published one, or
/// cannot be read, stays `published`. A carry failure keeps the local tip
/// as `failed`, with the pushed head and reason, so a later claim on this
/// host resumes the reviewer fix instead of reverting to the pushed head.
fn carry_published<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: Option<&Path>,
    branch: &str,
    published_sha: &str,
    task_id: &str,
    run_id: &str,
) -> CandidateCarryOutput {
    let mut output = CandidateCarryOutput {
        task_id: Some(task_id.into()),
        branch: Some(branch.into()),
        head_sha: Some(published_sha.into()),
        ..CandidateCarryOutput::new(CandidateCarry::Published)
    };
    let Some(workspace_path) = workspace_path else {
        return output;
    };
    let Some(local_sha) = branch_tip(
        &host.run_settings().execution.delivery,
        workspace_path,
        branch,
    )
    .filter(|tip| tip != published_sha) else {
        return output;
    };
    output.head_sha = Some(local_sha.clone());
    output.published_sha = Some(published_sha.into());
    match carry_to_durable_ref(host, workspace_path, branch, &local_sha, task_id, run_id) {
        Ok(durable_ref) => {
            output.carry = CandidateCarry::Durable;
            output.durable_ref = Some(durable_ref);
        }
        Err(reason) => {
            tracing::warn!(
                run_id,
                task_id,
                published_sha,
                local_sha,
                error = %reason,
                "commits past the claimed leaf's published head could not be carried"
            );
            output.carry = CandidateCarry::Failed;
            output.reason = Some(reason);
        }
    }
    output
}

/// The commit `refs/heads/<branch>` names in `workspace_path`, if any.
fn branch_tip(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    branch: &str,
) -> Option<String> {
    git_output(
        process_env,
        workspace_path,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
    )
    .ok()
    .map(|sha| sha.trim().to_string())
    .filter(|sha| !sha.is_empty())
}

/// Push the committed candidate `head_sha` on `branch` to
/// `refs/orbit/candidates/<task_id>/<run_id>` on `origin`, so a run on any
/// host can fetch it. Returns the ref, or the bounded push diagnostic.
/// [ORB-14905] An owner-local hold carries its candidate the same way.
pub(in crate::executor::automation::vcs) fn carry_to_durable_ref<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    branch: &str,
    head_sha: &str,
    task_id: &str,
    run_id: &str,
) -> Result<String, String> {
    let durable_ref = format!("{CANDIDATE_REF_PREFIX}{task_id}/{run_id}");
    push_candidate_ref(host, workspace_path, branch, head_sha, &durable_ref).map(|()| durable_ref)
}

/// Push `commit`, made in the checkout of `branch`, to `target_ref` under
/// `refs/orbit/candidates/` on `origin`. The error is the bounded push
/// diagnostic.
pub(in crate::executor::automation::vcs) fn push_candidate_ref<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    branch: &str,
    commit: &str,
    target_ref: &str,
) -> Result<(), String> {
    ensure_origin_publishes_elsewhere(
        &host.run_settings().execution.delivery,
        workspace_path,
        branch,
    )
    .and_then(|_| {
        host.run_private_vcs_operation(
            CANDIDATE_REF_PUSH,
            json!({
                "repo_root": workspace_path.to_string_lossy(),
                "head_sha": commit,
                "target_ref": target_ref,
            }),
        )
    })
    .map(|_| ())
    .map_err(|error| {
        let reason = error.to_string();
        let reason = reason.trim();
        reason[..floor_char_boundary(reason, MAX_CARRY_REASON_BYTES)].to_string()
    })
}

fn none(reason: &str) -> CandidateCarryOutput {
    CandidateCarryOutput {
        reason: Some(reason.into()),
        ..CandidateCarryOutput::new(CandidateCarry::None)
    }
}
