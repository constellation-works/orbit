//! Authenticate a stopped `blocked_adoption_conflict` failure handoff.
//!
//! When a repair run adopts a conflicting candidate (`resume_candidate` with
//! `repair.trigger = conflict`), fails before implementation executes, and its
//! terminal `pr_failure_handoff` returns `blocked_adoption_conflict`, nothing
//! was committed or pushed and the open pull request stayed on its previously
//! published head. This module proves those invariants from the host
//! checkpoints, V2 audit trail, retained conflict worktree, and saved
//! `adoption-conflict-<run>.patch` artifact so a subsequent authorized
//! `source_repair` can recover the existing publication while keeping every
//! fail-closed refusal whenever implementation or publication ran.

use orbit_types::workflow::FailureHandoffDecision;
use orbit_types::workflow::activity_job::JobV2Step;
use std::collections::BTreeSet;

use super::conflict_verify::*;
use crate::app::run::resume::source_repair::observation::authenticated_checkpoint;
use crate::app::run::resume::source_repair::*;
use crate::app::task;
use crate::app::task::FinalRecoveryOutcome;
use crate::runtime::Host;
use crate::runtime::Stored;

/// Host actions that mutate, validate, review or publish a candidate and must
/// never have executed in a `blocked_adoption_conflict` run admitted as a
/// zero-edit successor.
const PROTECTED_POST_ADOPTION_ACTIONS: [&str; 9] = [
    "git_commit",
    "git_push",
    "pr_open",
    "pr_prepare",
    "git_rebase",
    "candidate_validate",
    "review_gate_settle",
    "pr_complete",
    "pr_promote",
];

/// Authenticated identity extracted from a `blocked_adoption_conflict` run
/// that produced no commits, publications, or edits beyond candidate adoption.
pub(in crate::app::run::resume::source_repair) struct VerifiedAdoptionConflict {
    pub(in crate::app::run::resume::source_repair) branch: String,
    pub(in crate::app::run::resume::source_repair) worktree_base_sha: String,
    pub(in crate::app::run::resume::source_repair) reused_head_sha: String,
    pub(in crate::app::run::resume::source_repair) pull_request: String,
}

/// Inputs needed to verify a `blocked_adoption_conflict` run's retained
/// worktree against its recorded handoff and patch artifact.
pub(super) struct WorktreeConflictCheck<'a> {
    pub(super) run: &'a JobRun,
    pub(super) task: &'a Task,
    pub(super) handoff_output: &'a Value,
    pub(super) resumed_output: &'a Value,
    pub(super) worktree_base: &'a str,
    pub(super) source_sha: &'a str,
    pub(super) handoff_conflicts: &'a [&'a str],
}

/// Whether `state` recorded `pr_failure_handoff` with
/// `decision = blocked_adoption_conflict`.
pub(in crate::app::run::resume::source_repair) fn is_blocked_adoption_conflict_handoff(
    state: &PipelineState,
) -> bool {
    state
        .failure_activity_checkpoint
        .as_ref()
        .is_some_and(|checkpoint| {
            checkpoint.activity_name == "pr_failure_handoff"
                && FailureHandoffDecision::from_output(&checkpoint.output)
                    == Some(FailureHandoffDecision::BlockedAdoptionConflict)
        })
}

/// Whether `step` has id `target` or contains a nested step with id `target`.
pub(in crate::app::run::resume::source_repair) fn step_contains_id(
    step: &JobV2Step,
    target: &str,
) -> bool {
    if step.id == target {
        return true;
    }
    match &step.body {
        JobV2StepBody::Loop { loop_ } => loop_.steps.iter().any(|s| step_contains_id(s, target)),
        JobV2StepBody::Parallel { parallel } => parallel
            .branches
            .iter()
            .any(|s| step_contains_id(s, target)),
        JobV2StepBody::FanOut { fan_out, .. } => step_contains_id(&fan_out.worker, target),
        JobV2StepBody::Target(_) | JobV2StepBody::TargetRef(_) => false,
    }
}

pub(super) fn collect_step_ids<'a>(step: &'a JobV2Step, out: &mut BTreeSet<&'a str>) {
    out.insert(step.id.as_str());
    match &step.body {
        JobV2StepBody::Loop { loop_ } => {
            for child in &loop_.steps {
                collect_step_ids(child, out);
            }
        }
        JobV2StepBody::Parallel { parallel } => {
            for child in &parallel.branches {
                collect_step_ids(child, out);
            }
        }
        JobV2StepBody::FanOut { fan_out, .. } => collect_step_ids(&fan_out.worker, out),
        JobV2StepBody::Target(_) | JobV2StepBody::TargetRef(_) => {}
    }
}

pub(super) fn collect_step_activities<'a>(step: &'a JobV2Step, out: &mut BTreeSet<&'a str>) {
    match &step.body {
        JobV2StepBody::Target(target) => {
            if let Some(name) = target.activity_name.as_deref() {
                out.insert(name);
            }
        }
        JobV2StepBody::Loop { loop_ } => {
            for child in &loop_.steps {
                collect_step_activities(child, out);
            }
        }
        JobV2StepBody::Parallel { parallel } => {
            for child in &parallel.branches {
                collect_step_activities(child, out);
            }
        }
        JobV2StepBody::FanOut { fan_out, .. } => collect_step_activities(&fan_out.worker, out),
        JobV2StepBody::TargetRef(_) => {}
    }
}

pub(super) fn step_has_protected_action(step: &JobV2Step) -> bool {
    match &step.body {
        JobV2StepBody::Target(target) => matches!(
            &target.spec,
            ActivityV2Spec::Deterministic(spec)
                if PROTECTED_POST_ADOPTION_ACTIONS.contains(&spec.action.as_str())
        ),
        JobV2StepBody::Loop { loop_ } => loop_.steps.iter().any(step_has_protected_action),
        JobV2StepBody::Parallel { parallel } => {
            parallel.branches.iter().any(step_has_protected_action)
        }
        JobV2StepBody::FanOut { fan_out, .. } => step_has_protected_action(&fan_out.worker),
        JobV2StepBody::TargetRef(_) => false,
    }
}

pub(super) fn collect_protected_step_ids<'a>(step: &'a JobV2Step, out: &mut BTreeSet<&'a str>) {
    match &step.body {
        JobV2StepBody::Target(target) => {
            if matches!(
                &target.spec,
                ActivityV2Spec::Deterministic(spec)
                    if PROTECTED_POST_ADOPTION_ACTIONS.contains(&spec.action.as_str())
            ) {
                out.insert(step.id.as_str());
            }
        }
        JobV2StepBody::Loop { loop_ } => {
            for child in &loop_.steps {
                collect_protected_step_ids(child, out);
            }
        }
        JobV2StepBody::Parallel { parallel } => {
            for child in &parallel.branches {
                collect_protected_step_ids(child, out);
            }
        }
        JobV2StepBody::FanOut { fan_out, .. } => collect_protected_step_ids(&fan_out.worker, out),
        JobV2StepBody::TargetRef(_) => {}
    }
}

/// Prove that `run` is a conclusively stopped `blocked_adoption_conflict` run
/// that adopted a conflicting published candidate, never started implementation
/// or publication, and left no edits beyond the recorded adoption conflict.
pub(in crate::app::run::resume::source_repair) fn authenticate_blocked_adoption_conflict(
    rt: &Stored,
    run: &JobRun,
    task: &Task,
    state: &PipelineState,
    definition: &JobV2,
    require_spec_match: bool,
) -> Result<VerifiedAdoptionConflict, OrbitError> {
    let id = run.run_id.as_str();
    if run.state != JobRunState::Failed
        || run.finished_at.is_none()
        || run_owner_liveness(run) != RunOwnerLiveness::Stopped
        || run.job_id != orbit_types::workflow::TASK_PR_PIPELINE_JOB
        || state.run_id != id
        || state.job_id != run.job_id
    {
        return Err(refuse(
            "blocked_adoption_conflict run must be a conclusively stopped owner-local pipeline failure",
        ));
    }
    let checkpoint = state
        .failure_activity_checkpoint
        .as_ref()
        .ok_or_else(|| refuse("blocked_adoption_conflict receipt missing"))?;
    if !crate::app::run::resume::source_repair::handoff::routes_failure_handoff(
        definition, checkpoint,
    ) {
        return Err(refuse(
            "blocked_adoption_conflict activity disagrees: the definition and checkpoint do not both name pr_failure_handoff",
        ));
    }
    let output = &checkpoint.output;
    if field(output, "phase")? != "failure_handoff"
        || FailureHandoffDecision::from_output(output)
            != Some(FailureHandoffDecision::BlockedAdoptionConflict)
        || field(output, "task_id")? != task.id
        || field(output, "handoff_run_id")? != id
        || field(output, "failed_step_id")? != checkpoint.failed_step_id
        || output.get("published").and_then(Value::as_bool) != Some(false)
        || output.get("pr_created").and_then(Value::as_bool) != Some(false)
        || output.get("candidate_preserved").and_then(Value::as_bool) != Some(true)
    {
        return Err(refuse(
            "blocked_adoption_conflict receipt disagrees with its run or preservation state",
        ));
    }
    let spec_digest = field(output, "task_spec_digest")?;
    if require_spec_match && !task.spec_digest_matches(spec_digest) {
        return Err(refuse(
            "failure-handoff task specification digest disagrees: the task's description or \
             acceptance criteria changed after the handoff; retain the original host receipt",
        ));
    }
    let handoff_branch = field(output, "branch")?;
    let handoff_head = field(output, "head_sha")?;
    if !observation::is_exact_sha(handoff_head) {
        return Err(refuse("blocked_adoption_conflict head_sha is not exact"));
    }
    let handoff_conflicts = non_empty_string_array(output.get("conflicting_paths"))
        .ok_or_else(|| refuse("blocked_adoption_conflict receipt lacks conflicting_paths"))?;

    let worktree = authenticated_checkpoint(definition, state, "worktree", "worktree_setup")?;
    if field(worktree, "job_run_id")? != id {
        return Err(refuse(
            "blocked_adoption_conflict worktree owner does not match the failed run",
        ));
    }
    let worktree_base = field(worktree, "base_sha")?;
    if !observation::is_exact_sha(worktree_base) || handoff_head != worktree_base {
        return Err(refuse(
            "blocked_adoption_conflict HEAD moved past the immutable worktree base; reconcile its candidate explicitly",
        ));
    }

    let adoption = definition
        .steps
        .iter()
        .position(|step| {
            matches!(
                &step.body,
                JobV2StepBody::Target(target)
                    if matches!(
                        &target.spec,
                        ActivityV2Spec::Deterministic(spec) if spec.action == "candidate_resume"
                    )
            )
        })
        .ok_or_else(|| refuse("blocked_adoption_conflict execution has no adoption boundary"))?;
    let adoption_id = definition.steps[adoption].id.as_str();
    let resumed = authenticated_checkpoint(definition, state, adoption_id, "candidate_resume")?;
    if field(resumed, "phase")? != "candidate_resume"
        || field(resumed, "outcome")? != "resumed_repaired"
        || resumed.get("implement").and_then(Value::as_bool) != Some(true)
        || field(resumed, "base_sha")? != worktree_base
        || resumed["repair"]["trigger"] != "conflict"
    {
        return Err(refuse(
            "blocked_adoption_conflict adoption checkpoint disagrees with conflict recovery",
        ));
    }
    let adopted_conflicts = non_empty_string_array(resumed["repair"].get("conflicting_paths"))
        .ok_or_else(|| refuse("blocked_adoption_conflict adoption lacks conflicting_paths"))?;
    if handoff_conflicts
        .iter()
        .any(|path| !adopted_conflicts.contains(path))
    {
        return Err(refuse(
            "blocked_adoption_conflict paths are not a subset of the adopted conflict",
        ));
    }
    let reused_branch = field(resumed, "reused_branch")?;
    let reused_head_sha = field(resumed, "reused_head_sha")?;
    let prior_pr = field(resumed, "prior_pull_request")?;
    let source_sha = field(resumed, "source_sha")?;
    if !observation::is_exact_sha(reused_head_sha)
        || !observation::is_exact_sha(source_sha)
        || handoff_branch != reused_branch
        || output.get("pull_request").and_then(Value::as_str) != Some(prior_pr)
    {
        return Err(refuse(
            "blocked_adoption_conflict publication branch or PR identity disagrees with adoption",
        ));
    }

    verify_no_post_adoption_steps(run, state, definition, adoption, &checkpoint.failed_step_id)?;
    verify_no_implementation_audit(rt, run, definition, adoption, &checkpoint.failed_step_id)?;
    verify_worktree_matches_adoption_conflict(
        rt,
        &WorktreeConflictCheck {
            run,
            task,
            handoff_output: output,
            resumed_output: resumed,
            worktree_base,
            source_sha,
            handoff_conflicts: &handoff_conflicts,
        },
    )?;

    Ok(VerifiedAdoptionConflict {
        branch: reused_branch.to_string(),
        worktree_base_sha: worktree_base.to_string(),
        reused_head_sha: reused_head_sha.to_string(),
        pull_request: prior_pr.to_string(),
    })
}

/// Whether `tip` on local `branch` is explained by a conclusively stopped
/// `blocked_adoption_conflict` run for `task` that adopted `published_head` on
/// `branch` and left `branch` at its immutable worktree base without advancing
/// `origin`.
pub(in crate::app::run::resume::source_repair) fn adoption_conflict_explains_tip_with(
    rt: &Host,
    task: &Task,
    source: &JobRun,
    branch: &str,
    published_head: &str,
    tip: &str,
) -> Result<bool, OrbitError> {
    if run_explains_conflict_tip(rt, task, source, branch, published_head, tip)? {
        return Ok(true);
    }
    let runs = rt
        .stored()
        .stores()
        .jobs()
        .list_job_runs_filtered(&JobRunQuery {
            job_id: Some(orbit_types::workflow::TASK_PR_PIPELINE_JOB.into()),
            task_id: Some(task.id.clone()),
            limit: Some(crate::app::run::resume::source_repair::successor::SUCCESSOR_CHAIN_WINDOW),
            include_steps: false,
            ..Default::default()
        })?;
    for listed in runs {
        if listed.run_id == source.run_id
            || listed.state != JobRunState::Failed
            || listed.created_at <= source.created_at
        {
            continue;
        }
        let Some(run) = crate::app::run::get_job_run_backend(rt.stored(), &listed.run_id)? else {
            continue;
        };
        if run_explains_conflict_tip(rt, task, &run, branch, published_head, tip)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn run_explains_conflict_tip(
    rt: &Host,
    task: &Task,
    run: &JobRun,
    branch: &str,
    published_head: &str,
    tip: &str,
) -> Result<bool, OrbitError> {
    if run.state != JobRunState::Failed {
        return Ok(false);
    }
    let Some(state) = crate::app::run::read_run_state(rt.stored(), &run.run_id)? else {
        return Ok(false);
    };
    if !is_blocked_adoption_conflict_handoff(&state) {
        return Ok(false);
    }
    if !matches!(
        task::recorded_final_recovery(rt.stored(), &task.id, &run.run_id)?,
        Some(FinalRecoveryOutcome::Requeued | FinalRecoveryOutcome::Escalated { .. })
    ) {
        return Ok(false);
    }
    let Ok(definition) = source_repair_definition(rt, run) else {
        return Ok(false);
    };
    let Ok(verified) =
        authenticate_blocked_adoption_conflict(rt.stored(), run, task, &state, &definition, false)
    else {
        return Ok(false);
    };
    Ok(verified.branch == branch
        && verified.worktree_base_sha == tip
        && verified.reused_head_sha == published_head)
}

/// Whether an existing `source_repair` reservation on the same `(PR, head)`
/// ended in an authenticated `blocked_adoption_conflict` run (which never
/// started implementation or advanced the PR head), so a fresh authorization
/// on that unchanged head may be reserved within the PR repair budget.
pub(in crate::app::run::resume::source_repair) fn reservation_ended_in_blocked_adoption_conflict(
    rt: &Host,
    task: &Task,
    record: &SourceRepairAdmission,
) -> Result<bool, OrbitError> {
    let Some(run) = source_repair_linked_run(
        rt.stored(),
        &task.id,
        &record.binding.source_run_id,
        &record.request_key,
    )?
    else {
        return Ok(false);
    };
    if run.state != JobRunState::Failed {
        return Ok(false);
    }
    if !matches!(
        task::recorded_final_recovery(rt.stored(), &task.id, &run.run_id)?,
        Some(FinalRecoveryOutcome::Requeued | FinalRecoveryOutcome::Escalated { .. })
    ) {
        return Ok(false);
    }
    let Some(state) = crate::app::run::read_run_state(rt.stored(), &run.run_id)? else {
        return Ok(false);
    };
    if !is_blocked_adoption_conflict_handoff(&state) {
        return Ok(false);
    }
    let Ok(definition) = source_repair_definition(rt, &run) else {
        return Ok(false);
    };
    let Ok(verified) =
        authenticate_blocked_adoption_conflict(rt.stored(), &run, task, &state, &definition, false)
    else {
        return Ok(false);
    };
    Ok(verified.pull_request == record.binding.pull_request
        && verified.reused_head_sha == record.binding.head_sha
        && verified.branch == record.binding.branch)
}
