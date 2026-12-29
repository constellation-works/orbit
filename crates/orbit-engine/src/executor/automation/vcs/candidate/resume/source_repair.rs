//! Continue only the candidate a durable operator reservation admitted.

use orbit_common::OrbitError;
use orbit_types::task::Task;
use orbit_types::workflow::{
    FailureHandoffDecision, JobRun, JobRunState, RunCompletion,
    SOURCE_REPAIR_RETAINED_PATCH_APPLIED, SourceRepairAdmission, SourceRepairBinding,
    TASK_PR_PIPELINE_JOB, is_claimed_run, run_completion, source_repair_authorizations,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

use super::adopt::{Adoption, adopt_published_branch_with_conflict_tips};
use super::apply::{Applied, apply, output, record};
use super::retained_patch::{RetainedApplied, apply_retained_patch};
use super::{Candidate, Outcome};
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle, VcsEnvironment};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::commit::handoff::completed_task_ids_from_input;
use crate::executor::automation::vcs::commit::retry_lineage::repair_ledger_runs;
use crate::executor::automation::vcs::git::git_output;
use crate::executor::automation::vcs::pr::PullRequestStatus;
use crate::executor::automation::vcs::pr::identity;
use crate::executor::automation::vcs::pr::read_pr_status;

/// The admitted repair run and the retained edits its admission binds.
struct RetainedTarget<'a> {
    run: &'a JobRun,
    task: &'a Task,
    admission: &'a SourceRepairAdmission,
    bound: &'a orbit_types::workflow::SourceRepairRetainedPatch,
}

pub(super) fn continue_source<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    run: &JobRun,
    task: &Task,
    request: &Value,
    workspace: &Path,
    base: &str,
) -> Result<Value, OrbitError> {
    let refused = |reason: &str| OrbitError::Execution(format!("source repair refused: {reason}"));
    let admission: SourceRepairAdmission =
        serde_json::from_value(request.clone()).map_err(|_| refused("unreadable admission"))?;
    let binding = &admission.binding;
    host.validate_source_repair(&run.run_id)?;
    if run.retry_source_run_id.as_deref() != Some(binding.source_run_id.as_str())
        || task.id != binding.task_id
        || task.job_run_id.as_deref() != Some(run.run_id.as_str())
        || run.input.as_ref().is_none_or(|input| {
            run_completion(input) != Some(RunCompletion::Review) || input["auto_fix"] != false
        })
        || host.local_machine_id().as_deref() != Some(binding.machine_id.as_str())
    {
        return Err(refused("run/task/scope/authority binding changed"));
    }
    let reserved = source_repair_authorizations(&host.get_task_history(&task.id)?)
        .map_err(|_| refused("unreadable operator authorization history"))?
        .iter()
        .any(|record| serde_json::to_value(record).is_ok_and(|value| value == *request));
    if !reserved {
        return Err(refused("durable operator reservation missing"));
    }
    let origin = git_output(
        &host.run_settings().execution.delivery,
        workspace,
        &["config", "--get", "remote.origin.url"],
    )?;
    if origin != binding.remote_url {
        return Err(refused("repository remote changed"));
    }
    let remote = git_output(
        &host.run_settings().execution.delivery,
        workspace,
        &[
            "ls-remote",
            "--exit-code",
            "origin",
            &format!("refs/heads/{}", binding.branch),
        ],
    )?;
    if remote.split_whitespace().next() != Some(binding.head_sha.as_str()) {
        return Err(refused("published branch lease changed"));
    }
    let pr = read_pr_status(host, workspace, &binding.pull_request)?;
    if pr.url.as_deref() != Some(binding.pull_request_url.as_str())
        || pr.state.as_deref() != Some("OPEN")
        || pr.number.map(|n| n.to_string()).as_deref() != Some(binding.pull_request.as_str())
        || pr.head_sha.as_deref() != Some(binding.head_sha.as_str())
        || pr.head_branch.as_deref() != Some(binding.branch.as_str())
        || pr.base_branch.as_deref() != Some(binding.base_branch.as_str())
        || pr.auto_merge_enabled != Some(false)
        || pr.merge_commit.is_some()
        || pr.merged_at.is_some()
    {
        return Err(refused("PR identity or merge intent changed"));
    }
    // The remote and PR stay bound to the published head; the candidate is
    // the certified local tip when the binding carries one, and the push step
    // publishes it under a lease on the published head (`reused_head_sha`).
    let candidate = Candidate {
        run_id: Some(binding.source_run_id.clone()),
        branch: binding.branch.clone(),
        head_sha: binding.candidate_head().into(),
        durable_ref: binding.candidate_ref.clone(),
        failed_step_id: "operator_source_repair".into(),
        needs_review_repair: false,
        held: false,
        claim: None,
        source_claim_id: None,
        source_machine_id: None,
        landing_handoff_id: None,
        published: true,
        pull_request: Some(binding.pull_request.clone()),
        pull_request_head: Some(binding.branch.clone()),
        interrupted_review: None,
        landing_stop: None,
        evidence_findings: None,
    };
    let mut conflict_tips = authenticated_conflict_tips(host, &task.id, binding)?;
    conflict_tips.extend(binding.held_resume_tip.clone());
    // A refusal never falls back to a new branch/PR or a fresh implementation.
    match adopt_published_branch_with_conflict_tips(
        &host.run_settings().execution.delivery,
        workspace,
        &task.id,
        &candidate,
        &binding.head_sha,
        &conflict_tips,
    )? {
        Adoption::Adopted => {}
        Adoption::Refused(reason) => return Err(refused(&reason)),
    }
    let mut repair = json!({
        "trigger": "continuation",
        "failed_step_id": "operator_source_repair",
        "output": admission.diagnosis
    });
    if admission.resident_repair_deadline().is_some() {
        repair["failed_step_id"] = json!("resident_source_repair");
    }
    let process_env = host.run_settings().execution.delivery.clone();
    match apply(
        &process_env,
        &candidate,
        &candidate.head_sha,
        workspace,
        base,
    )? {
        Applied::Refused(reason) => return Err(refused(&reason)),
        Applied::Conflict { paths, output } => {
            repair["trigger"] = json!("conflict");
            repair["conflicting_paths"] = json!(paths);
            repair["output"] = json!(format!("{}\n\n{output}", admission.diagnosis));
        }
        Applied::Clean | Applied::AlreadyPresent => {}
    }
    if let Some(bound) = &binding.retained_patch {
        let target = RetainedTarget {
            run,
            task,
            admission: &admission,
            bound,
        };
        apply_bound_retained_patch(host, &process_env, &target, workspace, &mut repair)?;
    }
    let outcome = Outcome::Repair(repair);
    record(host, task, &run.run_id, &candidate, &outcome)?;
    let mut result = output(&outcome, Some(&candidate), base);
    result["prior_pull_request"] = json!(binding.pull_request);
    result["prior_pull_request_head"] = json!(binding.branch);
    result["reused_branch"] = json!(binding.branch);
    result["reused_head_sha"] = json!(binding.head_sha);
    Ok(result)
}

/// Carry the operator-adopted final-recovery edits onto the adopted candidate
/// and tell the implementer they are there. A conflicting candidate cannot
/// take them: the exact bytes would land over conflict markers.
fn apply_bound_retained_patch<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    process_env: &dyn VcsEnvironment,
    target: &RetainedTarget<'_>,
    workspace: &Path,
    repair: &mut Value,
) -> Result<(), OrbitError> {
    let RetainedTarget {
        run,
        task,
        admission,
        bound,
    } = target;
    let refused = |reason: &str| OrbitError::Execution(format!("source repair refused: {reason}"));
    if repair["trigger"] != "continuation" {
        return Err(refused(
            "the candidate conflicts with the base, so the retained final-recovery edits cannot be applied over it; inspect again on a clean candidate",
        ));
    }
    let bytes = host
        .source_repair_retained_patch(&run.run_id)?
        .ok_or_else(|| refused("bound retained final-recovery edits are unavailable"))?;
    let note = format!(
        "Retained final-recovery edits from run {} (sha256 {}) are applied as uncommitted changes: {}.",
        admission.binding.source_run_id,
        bound.sha256,
        bound.paths.join(", ")
    );
    match apply_retained_patch(process_env, workspace, bound, &bytes)? {
        RetainedApplied::Refused(reason) => return Err(refused(&reason)),
        RetainedApplied::Clean => {
            repair["output"] = json!(format!("{}\n\n{note}", admission.diagnosis));
        }
        RetainedApplied::Conflict {
            paths,
            output,
            preserved_sides,
        } => {
            repair["trigger"] = json!("conflict");
            repair["conflicting_paths"] = json!(paths);
            if preserved_sides.is_empty() {
                repair["output"] = json!(format!("{}\n\n{note}\n\n{output}", admission.diagnosis));
            } else {
                let side_notes = preserved_sides
                    .iter()
                    .map(|side| {
                        let mut detail = format!(
                            "- `{}`: working copy holds the current/integration version{}; retained edit is saved at `{}`",
                            side.path,
                            side.current_path
                                .as_deref()
                                .map(|path| format!(" (also saved at `{path}`)"))
                                .unwrap_or_default(),
                            side.retained_path,
                        );
                        if let Some(base) = &side.base_path {
                            detail.push_str(&format!("; common ancestor is saved at `{base}`"));
                        }
                        detail
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                repair["retained_conflict_sides"] = json!(
                    preserved_sides
                        .iter()
                        .map(|side| json!({
                            "path": side.path,
                            "retained_path": side.retained_path,
                            "current_path": side.current_path,
                            "base_path": side.base_path,
                        }))
                        .collect::<Vec<_>>()
                );
                repair["output"] = json!(format!(
                    "{}\n\n{note}\n\nConflicting binary or unmarked sides preserved under `.orbit/tmp/`:\n{side_notes}\n\n{output}",
                    admission.diagnosis
                ));
            }
        }
    }
    repair["retained_patch"] = json!({
        "source_run_id": admission.binding.source_run_id,
        "sha256": bound.sha256,
        "paths": bound.paths,
    });
    host.apply_task_automation_update(
        &task.id,
        crate::context::TaskAutomationUpdate {
            status_event: Some(SOURCE_REPAIR_RETAINED_PATCH_APPLIED.into()),
            status_note: Some(
                json!({"request_key":admission.request_key,
                    "source_run_id":admission.binding.source_run_id,
                    "sha256":bound.sha256,"run_id":run.run_id})
                .to_string(),
            ),
            ..Default::default()
        },
    )?;
    Ok(())
}

/// A host-authenticated completed owner candidate skips implementation after a
/// clean apply. All later validation, review and completion gates run afresh.
pub(super) fn continue_published_owner<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    run_id: &str,
    task: &Task,
    binding: &orbit_types::workflow::SourceRepairBinding,
    workspace: &Path,
    base: &str,
) -> Result<Value, OrbitError> {
    let refused =
        |reason: &str| OrbitError::Execution(format!("published candidate refused: {reason}"));
    let run = host
        .get_job_run(run_id)?
        .ok_or_else(|| refused("admitting run missing"))?;
    if task.job_run_id.as_deref() != Some(run_id)
        || binding.task_id != task.id
        || host.local_machine_id().as_deref() != Some(binding.machine_id.as_str())
        || run
            .executed_on
            .as_ref()
            .is_none_or(|o| o.machine_id != binding.machine_id)
        || run.job_id != orbit_types::workflow::TASK_PR_PIPELINE_JOB
        || run
            .input
            .as_ref()
            .is_none_or(|input| is_claimed_run(input) || input["task_ids"] != json!([task.id]))
        || !matches!(task.status, orbit_types::task::TaskStatus::InProgress)
        || !matches!(run.state, orbit_types::workflow::JobRunState::Running)
    {
        return Err(refused("admitting execution binding changed"));
    }
    if git_output(
        &host.run_settings().execution.delivery,
        workspace,
        &["config", "--get", "remote.origin.url"],
    )? != binding.remote_url
    {
        return Err(refused("repository changed"));
    }
    let pr = read_pr_status(host, workspace, &binding.pull_request)?;
    if !exact_open_pr(binding, &pr, &binding.head_sha) {
        return Err(refused(
            "provider PR or merge outcome changed; reconcile explicitly",
        ));
    }
    let candidate = Candidate {
        run_id: Some(binding.source_run_id.clone()),
        branch: binding.branch.clone(),
        head_sha: binding.candidate_head().into(),
        durable_ref: binding.candidate_ref.clone(),
        failed_step_id: "complete_pr".into(),
        needs_review_repair: false,
        held: false,
        claim: None,
        source_claim_id: None,
        source_machine_id: None,
        landing_handoff_id: None,
        published: true,
        pull_request: Some(binding.pull_request.clone()),
        pull_request_head: Some(binding.branch.clone()),
        interrupted_review: None,
        landing_stop: None,
        evidence_findings: None,
    };
    let outcome = match apply(
        &host.run_settings().execution.delivery,
        &candidate,
        &candidate.head_sha,
        workspace,
        base,
    )? {
        Applied::Clean => Outcome::Carried,
        Applied::Conflict { paths, output } => {
            Outcome::Repair(json!({"trigger":"conflict","conflicting_paths":paths,"output":output}))
        }
        Applied::AlreadyPresent => {
            return Err(refused(
                "published changes are already on the base; reconcile the existing PR",
            ));
        }
        Applied::Refused(reason) => return Err(refused(&reason)),
    };
    match adopt_published_branch_with_conflict_tips(
        &host.run_settings().execution.delivery,
        workspace,
        &task.id,
        &candidate,
        &binding.head_sha,
        binding.held_resume_tip.as_slice(),
    )? {
        Adoption::Adopted => {}
        Adoption::Refused(reason) => return Err(refused(&reason)),
    }
    record(host, task, run_id, &candidate, &outcome)?;
    let mut result = output(&outcome, Some(&candidate), base);
    result["published_binding"] =
        serde_json::to_value(binding).map_err(|e| refused(&e.to_string()))?;
    result["reused_branch"] = json!(binding.branch);
    result["reused_head_sha"] = json!(binding.head_sha);
    result["prior_pull_request"] = json!(binding.pull_request);
    result["prior_pull_request_head"] = json!(binding.branch);
    Ok(result)
}

/// Publication reads the immutable run input, not a caller-shaped candidate
/// checkpoint. The owner pipeline and claimed pipeline pass different fields.
pub(in crate::executor::automation::vcs) fn publication_admission<
    H: RunLifecycle + ReviewGate + ?Sized,
>(
    host: &H,
    input: &Value,
) -> Result<Option<orbit_types::workflow::SourceRepairBinding>, OrbitError> {
    let run_id = input_string_field(input, "run_id");
    let job_run_id = input_string_field(input, "job_run_id");
    let Some(id) = run_id.as_deref().or(job_run_id.as_deref()) else {
        return Ok(None);
    };
    let Some(admission) = host.source_repair_admission(id)? else {
        if let Some(binding) = host.owner_publication_binding(id)? {
            return Ok(Some(binding));
        }
        // Fail closed when an executing run differs from the worktree owner
        // and carries no authenticated adoption of its own, yet the owner
        // holds a published admission or binding.
        if let Some(owner_id) = job_run_id.as_deref().filter(|owner| *owner != id)
            && (host.source_repair_admission(owner_id)?.is_some()
                || host.read_run_state(owner_id)?.is_some_and(|state| {
                    state
                        .pipeline
                        .get("resume_candidate")
                        .and_then(|resumed| resumed.get("published_binding"))
                        .is_some_and(|value| !value.is_null())
                }))
        {
            return Err(OrbitError::Execution(
                "source repair refused: published adoption authority changed".into(),
            ));
        }
        return Ok(None);
    };
    let run = host
        .get_job_run(id)?
        .ok_or_else(|| OrbitError::Execution("source repair publication run missing".into()))?;
    let input = run
        .input
        .as_ref()
        .ok_or_else(|| OrbitError::Execution("source repair publication input missing".into()))?;
    if admission.binding.schema_version != 1
        || run
            .executed_on
            .as_ref()
            .is_none_or(|origin| origin.machine_id != admission.binding.machine_id)
        || !matches!(
            run.state,
            orbit_types::workflow::JobRunState::Pending
                | orbit_types::workflow::JobRunState::Running
        )
        || run.retry_source_run_id.as_deref() != Some(admission.binding.source_run_id.as_str())
        || host.local_machine_id().as_deref() != Some(admission.binding.machine_id.as_str())
        || run_completion(input) != Some(RunCompletion::Review)
        || input["auto_fix"] != false
    {
        return Err(OrbitError::Execution(
            "source repair publication authority changed".into(),
        ));
    }
    Ok(Some(admission.binding))
}

/// A before-landing reviewer fix or a later check repair follows this run's
/// own publication. Its explicit lease cannot authorize an unrelated caller
/// head.
pub(in crate::executor::automation::vcs) fn publication_lease<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
    binding: &orbit_types::workflow::SourceRepairBinding,
) -> Result<String, OrbitError> {
    let Some(lease) = input.get("lease_remote_sha").and_then(Value::as_str) else {
        return Ok(binding.head_sha.clone());
    };
    if !published_head_in_run(host, input, &binding.branch, &binding.pull_request, lease)? {
        return Err(OrbitError::Execution(
            "push_lease_lost: source repair review lease lacks this run's successful publication"
                .into(),
        ));
    }
    Ok(lease.into())
}

/// Whether `head` is a head this run published on `branch`: its recorded
/// successful `push` ([`published_in_run`]), or a head reached from that push
/// through the contiguous repair publications the host recorded for the same
/// pull request under this run or its authenticated retry ancestors. A
/// missing, foreign, discontinued or other-pull-request record ends the walk
/// without authority.
pub(in crate::executor::automation::vcs) fn published_head_in_run<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
    branch: &str,
    pr_number: &str,
    head: &str,
) -> Result<bool, OrbitError> {
    if published_in_run(host, input, branch, head)? {
        return Ok(true);
    }
    let (Some(run_id), Some(task_id)) = (
        input_string_field(input, "run_id").or_else(|| input_string_field(input, "job_run_id")),
        completed_task_ids_from_input(input).and_then(|ids| ids.into_iter().min()),
    ) else {
        return Ok(false);
    };
    let ledger_runs = repair_ledger_runs(host, &run_id)?;
    let pushes =
        orbit_types::workflow::pr_auto_fix_pushes(&host.get_task_history(&task_id)?, pr_number)?;
    let mut current = head.to_string();
    // Each recorded push is crossed at most once, so a looped record ends.
    for _ in 0..pushes.len() {
        let Some(push) = pushes
            .iter()
            .find(|push| ledger_runs.contains(&push.run_id) && push.to_head_sha == current)
        else {
            return Ok(false);
        };
        current = push.from_head_sha.clone();
        if published_in_run(host, input, branch, &current)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the run `input` names recorded a successful `push` phase of
/// `branch` at exactly `head` in its own pipeline job. A missing run, state
/// or checkpoint, another run's push, or a different branch or local sha is
/// not this run's publication.
pub(in crate::executor::automation::vcs) fn published_in_run<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
    branch: &str,
    head: &str,
) -> Result<bool, OrbitError> {
    let Some(id) =
        input_string_field(input, "run_id").or_else(|| input_string_field(input, "job_run_id"))
    else {
        return Ok(false);
    };
    let Some(state) = host.read_run_state(&id)? else {
        return Ok(false);
    };
    let Some(published) = state.pipeline.get("push") else {
        return Ok(false);
    };
    Ok(state.run_id == id
        && state.job_id == orbit_types::workflow::TASK_PR_PIPELINE_JOB
        && published["phase"] == "push"
        && published["branch"] == branch
        && published["local_sha"] == head
        && state.step_outputs.iter().any(|(index, output)| {
            output == published
                && state.step_states.get(index)
                    == Some(&orbit_types::workflow::JobRunState::Success)
        }))
}

pub(in crate::executor::automation::vcs) fn exact_open_pr(
    binding: &orbit_types::workflow::SourceRepairBinding,
    pr: &PullRequestStatus,
    expected_head: &str,
) -> bool {
    identity::mismatches(binding, pr, expected_head).is_empty()
}

/// Worktree base tips recorded by stopped `blocked_adoption_conflict` runs
/// whose admission was already verified by `host.validate_source_repair`.
/// Those runs renamed the published branch onto their base commit and left
/// conflict markers uncommitted without advancing `origin`.
fn authenticated_conflict_tips<H: RunLifecycle + HostEnvironment + ?Sized>(
    host: &H,
    task_id: &str,
    binding: &SourceRepairBinding,
) -> Result<Vec<String>, OrbitError> {
    let mut run_ids = BTreeSet::new();
    run_ids.insert(binding.source_run_id.clone());
    if let Some(superseded) = &binding.superseded {
        run_ids.insert(superseded.run_id.clone());
    }
    if let Ok(runs) = host.list_job_runs_for_gc() {
        for run in runs {
            if run.job_id == TASK_PR_PIPELINE_JOB
                && run.state == JobRunState::Failed
                && run
                    .input
                    .as_ref()
                    .and_then(|input| input.get("task_ids"))
                    .and_then(Value::as_array)
                    .is_some_and(|ids| ids.len() == 1 && ids[0].as_str() == Some(task_id))
            {
                run_ids.insert(run.run_id);
            }
        }
    }
    let mut tips = Vec::new();
    for id in run_ids {
        let Some(run) = host.get_job_run(&id)? else {
            continue;
        };
        if run.state != JobRunState::Failed || run.finished_at.is_none() {
            continue;
        }
        let Some(state) = host.read_run_state(&id)? else {
            continue;
        };
        let Some(checkpoint) = state.failure_activity_checkpoint.as_ref() else {
            continue;
        };
        let output = &checkpoint.output;
        if checkpoint.activity_name != "pr_failure_handoff"
            || FailureHandoffDecision::from_output(output)
                != Some(FailureHandoffDecision::BlockedAdoptionConflict)
            || output.get("task_id").and_then(Value::as_str) != Some(task_id)
            || output.get("handoff_run_id").and_then(Value::as_str) != Some(id.as_str())
            || output.get("branch").and_then(Value::as_str) != Some(binding.branch.as_str())
            || output.get("published").and_then(Value::as_bool) != Some(false)
        {
            continue;
        }
        let Some(base_sha) = state
            .pipeline
            .get("worktree")
            .and_then(|w| w.get("base_sha"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let Some(head_sha) = output.get("head_sha").and_then(Value::as_str) else {
            continue;
        };
        if head_sha != base_sha {
            continue;
        }
        let Some(resumed) = state.pipeline.get("resume_candidate") else {
            continue;
        };
        if resumed.get("reused_branch").and_then(Value::as_str) == Some(binding.branch.as_str())
            && resumed.get("reused_head_sha").and_then(Value::as_str)
                == Some(binding.head_sha.as_str())
            && !tips.iter().any(|existing| existing == head_sha)
        {
            tips.push(head_sha.to_string());
        }
    }
    Ok(tips)
}
