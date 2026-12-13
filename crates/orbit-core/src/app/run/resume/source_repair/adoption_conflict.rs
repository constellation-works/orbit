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

use orbit_common::fs::git::{GIT_LOCAL_TIMEOUT, run_git_bytes_within};
use orbit_types::workflow::activity_job::{JobV2Step, V2AuditEvent, V2AuditEventKind};
use orbit_types::workflow::{
    FailureHandoffDecision, FinalRecoveryCheckpointOutcome, FinalRecoveryDecision,
};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use super::observation::authenticated_checkpoint;
use super::*;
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
pub(super) struct VerifiedAdoptionConflict {
    pub(super) branch: String,
    pub(super) worktree_base_sha: String,
    pub(super) reused_head_sha: String,
    pub(super) pull_request: String,
}

/// Inputs needed to verify a `blocked_adoption_conflict` run's retained
/// worktree against its recorded handoff and patch artifact.
struct WorktreeConflictCheck<'a> {
    run: &'a JobRun,
    task: &'a Task,
    handoff_output: &'a Value,
    resumed_output: &'a Value,
    worktree_base: &'a str,
    source_sha: &'a str,
    handoff_conflicts: &'a [&'a str],
}

/// Whether `state` recorded `pr_failure_handoff` with
/// `decision = blocked_adoption_conflict`.
pub(super) fn is_blocked_adoption_conflict_handoff(state: &PipelineState) -> bool {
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
pub(super) fn step_contains_id(step: &JobV2Step, target: &str) -> bool {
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

fn collect_step_ids<'a>(step: &'a JobV2Step, out: &mut BTreeSet<&'a str>) {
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

fn collect_step_activities<'a>(step: &'a JobV2Step, out: &mut BTreeSet<&'a str>) {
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

fn step_has_protected_action(step: &JobV2Step) -> bool {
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

fn collect_protected_step_ids<'a>(step: &'a JobV2Step, out: &mut BTreeSet<&'a str>) {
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
pub(super) fn authenticate_blocked_adoption_conflict(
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
    if !super::handoff::routes_failure_handoff(definition, checkpoint) {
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

fn verify_no_post_adoption_steps(
    run: &JobRun,
    state: &PipelineState,
    definition: &JobV2,
    adoption: usize,
    failed_step_id: &str,
) -> Result<(), OrbitError> {
    if super::successor::PUBLICATION_KEYS
        .iter()
        .any(|key| state.pipeline.get(key).is_some_and(|v| !v.is_null()))
        || run
            .steps
            .iter()
            .any(|step| super::successor::PUBLICATION_KEYS.contains(&step.target_id.as_str()))
    {
        return Err(refuse(
            "newer execution has candidate/publication evidence; reconcile it explicitly",
        ));
    }
    let mut protected_ids = BTreeSet::new();
    for (index, step) in definition.steps.iter().enumerate() {
        if step_has_protected_action(step) {
            if state.step_states.contains_key(&(index as u32)) {
                return Err(refuse(
                    "newer execution reached a candidate/publication action",
                ));
            }
            collect_protected_step_ids(step, &mut protected_ids);
        }
    }
    if protected_ids
        .iter()
        .any(|id| state.pipeline.get(*id).is_some_and(|v| !v.is_null()))
        || run
            .steps
            .iter()
            .any(|step| protected_ids.contains(step.target_id.as_str()))
    {
        return Err(refuse(
            "newer execution reached a candidate/publication action",
        ));
    }
    if state.final_recovery.as_ref().is_some_and(|recovery| {
        recovery.repair_commit.is_some()
            || matches!(
                recovery.outcome,
                Some(FinalRecoveryCheckpointOutcome::Resume)
            )
            || matches!(
                recovery.decision,
                Some(FinalRecoveryDecision::Resume { .. })
            )
    }) {
        return Err(refuse(
            "blocked_adoption_conflict final recovery resumed or mutated the checkout",
        ));
    }

    let failed_top_index = definition
        .steps
        .iter()
        .position(|step| step_contains_id(step, failed_step_id))
        .ok_or_else(|| refuse("blocked_adoption_conflict failed step is absent from definition"))?;
    if failed_top_index <= adoption
        || step_has_protected_action(&definition.steps[failed_top_index])
    {
        return Err(refuse(
            "blocked_adoption_conflict failed step is not a pre-publication step after adoption",
        ));
    }
    if let Some(commit_index) = definition.steps.iter().position(|step| {
        matches!(
            &step.body,
            JobV2StepBody::Target(target)
                if matches!(
                    &target.spec,
                    ActivityV2Spec::Deterministic(spec) if spec.action == "git_commit"
                )
        )
    }) && commit_index > adoption
        && failed_top_index >= commit_index
    {
        return Err(refuse(
            "blocked_adoption_conflict failed at or after commit; reconcile its candidate explicitly",
        ));
    }

    let mut pre_adoption_ids = BTreeSet::new();
    for step in &definition.steps[..=adoption] {
        collect_step_ids(step, &mut pre_adoption_ids);
    }
    let mut allowed_failed_ids = BTreeSet::new();
    collect_step_ids(&definition.steps[failed_top_index], &mut allowed_failed_ids);
    let mut post_adoption_ids = BTreeSet::new();
    for step in &definition.steps[adoption + 1..] {
        collect_step_ids(step, &mut post_adoption_ids);
    }

    if state.step_states.iter().any(|(index, status)| {
        *index as usize > adoption
            && !(*index as usize == failed_top_index && *status == JobRunState::Failed)
    }) {
        return Err(refuse(
            "newer failed execution progressed past adoption; resume or discard its candidate explicitly",
        ));
    }
    if post_adoption_ids
        .iter()
        .any(|id| state.pipeline.get(*id).is_some_and(|v| !v.is_null()))
    {
        return Err(refuse(
            "newer failed execution produced post-adoption step output; resume or discard its candidate explicitly",
        ));
    }
    if run.steps.iter().any(|step| {
        if step.target_id == run.job_id || pre_adoption_ids.contains(step.target_id.as_str()) {
            false
        } else if allowed_failed_ids.contains(step.target_id.as_str()) {
            step.state != JobRunState::Failed
        } else {
            true
        }
    }) {
        return Err(refuse(
            "newer failed execution recorded post-adoption step progress; resume or discard its candidate explicitly",
        ));
    }
    Ok(())
}

fn verify_no_implementation_audit(
    rt: &Stored,
    run: &JobRun,
    definition: &JobV2,
    adoption: usize,
    failed_step_id: &str,
) -> Result<(), OrbitError> {
    let failed_top_index = definition
        .steps
        .iter()
        .position(|step| step_contains_id(step, failed_step_id))
        .ok_or_else(|| refuse("blocked_adoption_conflict failed step is absent from definition"))?;
    let mut pre_adoption_ids = BTreeSet::new();
    let mut pre_adoption_activities = BTreeSet::new();
    for step in &definition.steps[..=adoption] {
        collect_step_ids(step, &mut pre_adoption_ids);
        collect_step_activities(step, &mut pre_adoption_activities);
    }
    let mut allowed_failed_ids = BTreeSet::new();
    let mut allowed_failed_activities = BTreeSet::new();
    collect_step_ids(&definition.steps[failed_top_index], &mut allowed_failed_ids);
    collect_step_activities(
        &definition.steps[failed_top_index],
        &mut allowed_failed_activities,
    );
    let mut protected_ids = BTreeSet::new();
    for step in &definition.steps {
        collect_protected_step_ids(step, &mut protected_ids);
    }
    let final_recovery_name = definition
        .final_recovery_activity
        .as_deref()
        .unwrap_or("final_recovery");

    let rows = crate::runtime::list_v2_audit_events(
        rt,
        orbit_store::contract::V2AuditEventFilter {
            workspace_id: rt.base().workspace_id()?,
            run_id: Some(run.run_id.clone()),
            source: Some("v2_envelope".into()),
            body_kinds: vec![
                "step_started".into(),
                "activity_started".into(),
                "cli_invocation_started".into(),
                "cli_invocation_process".into(),
                "provider_invocation_observed".into(),
                "fs_call_request".into(),
                "script_execution".into(),
                "step_recovery_attempted".into(),
            ],
            limit: Some(257),
            ..Default::default()
        },
    )?;
    if rows.len() > 256 {
        return Err(refuse(
            "newer execution audit exceeds the bounded inspection window",
        ));
    }

    let mut events = Vec::with_capacity(rows.len());
    let mut parents: HashMap<String, Option<String>> = HashMap::with_capacity(rows.len());
    let mut activities: HashMap<String, String> = HashMap::new();
    let mut started_steps: HashMap<String, String> = HashMap::new();
    for row in &rows {
        let event: V2AuditEvent = serde_json::from_str(&row.payload_json)
            .map_err(|error| refuse(format!("newer execution audit is unreadable: {error}")))?;
        parents.insert(
            event.envelope.event_id.clone(),
            event.envelope.parent_event_id.clone(),
        );
        match &event.kind {
            V2AuditEventKind::ActivityStarted { activity_name, .. } => {
                activities.insert(event.envelope.event_id.clone(), activity_name.clone());
            }
            V2AuditEventKind::StepStarted { step_id } => {
                started_steps.insert(event.envelope.event_id.clone(), step_id.clone());
            }
            _ => {}
        }
        events.push(event);
    }

    let is_strictly_under_final_recovery = |event_id: &str| -> bool {
        let mut current = parents.get(event_id).and_then(Option::as_deref);
        let mut saw_final_recovery = false;
        let mut steps = 0;
        while let Some(ancestor) = current {
            steps += 1;
            if steps > parents.len() {
                return false;
            }
            if let Some(step_id) = started_steps.get(ancestor)
                && allowed_failed_ids.contains(step_id.as_str())
            {
                return false;
            }
            if let Some(activity) = activities.get(ancestor) {
                if allowed_failed_ids.contains(activity.as_str())
                    || allowed_failed_activities.contains(activity.as_str())
                {
                    return false;
                }
                if activity == final_recovery_name {
                    saw_final_recovery = true;
                }
            }
            current = parents.get(ancestor).and_then(Option::as_deref);
        }
        saw_final_recovery
    };

    for event in &events {
        match &event.kind {
            V2AuditEventKind::StepStarted { step_id } => {
                if protected_ids.contains(step_id.as_str()) {
                    return Err(refuse(
                        "newer execution may have written a candidate before checkpointing; reconcile its outcome",
                    ));
                }
                if !pre_adoption_ids.contains(step_id.as_str())
                    && !allowed_failed_ids.contains(step_id.as_str())
                {
                    return Err(refuse(
                        "newer failed execution may have started implementation before checkpointing; resume or discard its candidate explicitly",
                    ));
                }
            }
            V2AuditEventKind::ActivityStarted { activity_name, .. } => {
                let allowed = pre_adoption_ids.contains(activity_name.as_str())
                    || pre_adoption_activities.contains(activity_name.as_str())
                    || allowed_failed_ids.contains(activity_name.as_str())
                    || allowed_failed_activities.contains(activity_name.as_str())
                    || activity_name == "pr_failure_handoff"
                    || activity_name == final_recovery_name;
                if !allowed {
                    return Err(refuse(
                        "newer failed execution started an activity beyond candidate adoption; resume or discard its candidate explicitly",
                    ));
                }
            }
            V2AuditEventKind::StepRecoveryAttempted { .. } => {
                return Err(refuse(
                    "newer failed execution started step recovery beyond candidate adoption; resume or discard its candidate explicitly",
                ));
            }
            V2AuditEventKind::CliInvocationStarted { .. }
            | V2AuditEventKind::CliInvocationProcess { .. }
            | V2AuditEventKind::ProviderInvocationObserved { .. }
            | V2AuditEventKind::FsCallRequest { .. }
            | V2AuditEventKind::ScriptExecution { .. }
                if !is_strictly_under_final_recovery(&event.envelope.event_id) =>
            {
                return Err(refuse(
                    "newer failed execution started implementation beyond candidate adoption; resume or discard its candidate explicitly",
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

fn verify_worktree_matches_adoption_conflict(
    rt: &Stored,
    check: &WorktreeConflictCheck<'_>,
) -> Result<(), OrbitError> {
    let WorktreeConflictCheck {
        run,
        task,
        handoff_output,
        resumed_output,
        worktree_base,
        source_sha,
        handoff_conflicts,
    } = *check;
    let artifact_name = format!("adoption-conflict-{}.patch", run.run_id);
    let recorded_artifact = task::get_task_artifact(rt, &task.id, &artifact_name)?;
    let expected_artifact_ref = format!("task artifact `{artifact_name}`");
    if handoff_output
        .get("retained_patch")
        .and_then(Value::as_str)
        .is_some_and(|value| value == expected_artifact_ref)
        && recorded_artifact.is_none()
    {
        return Err(refuse(
            "blocked_adoption_conflict patch artifact is missing from task storage",
        ));
    }

    let env = rt.base().env();
    let repo_root = &rt.base().paths().repo_root;
    let worktree_paths = orbit_engine::run_worktree_paths(env, repo_root, run)
        .map_err(|error| refuse(format!("conflict worktree path unreadable: {error}")))?;
    let Some(worktree) = worktree_paths.into_iter().find(|path| path.is_dir()) else {
        return Ok(());
    };

    let head = read_only_git_text(env, &worktree, &["rev-parse", "--verify", "HEAD"])?;
    if head.trim() != worktree_base {
        return Err(refuse(
            "conflict worktree HEAD moved past the recorded adoption base; reconcile its candidate explicitly",
        ));
    }

    let dirty_paths = read_worktree_dirty_paths(env, &worktree)?;
    let mut allowed_paths = adopted_candidate_paths(repo_root, worktree_base, source_sha)?;
    if let Some(retained) = resumed_output["repair"]
        .get("retained_patch")
        .and_then(|patch| patch.get("paths"))
        .and_then(Value::as_array)
    {
        for path in retained.iter().filter_map(Value::as_str) {
            allowed_paths.insert(path.to_string());
        }
    }
    if dirty_paths.iter().any(|path| !allowed_paths.contains(path)) {
        return Err(refuse(
            "newer failed execution left uncommitted work beyond the recorded adoption conflict; resume or discard its candidate explicitly",
        ));
    }

    if !orbit_engine::paths_have_unresolved_adoption_conflicts(env, &worktree, handoff_conflicts)? {
        return Err(refuse(
            "conflict worktree no longer holds the recorded unresolved adoption conflict; reconcile its edits explicitly",
        ));
    }

    let artifact = recorded_artifact.ok_or_else(|| {
        refuse(
            "blocked_adoption_conflict patch artifact is required while its conflict worktree \
             exists",
        )
    })?;
    let live_diff = orbit_engine::capture_uncommitted_diff(env, &worktree)?;
    if live_diff.as_deref() != Some(artifact.content.as_slice()) {
        return Err(refuse(
            "conflict worktree changed after blocked_adoption_conflict handoff; reconcile its edits explicitly",
        ));
    }
    Ok(())
}

/// Whether `tip` on local `branch` is explained by a conclusively stopped
/// `blocked_adoption_conflict` run for `task` that adopted `published_head` on
/// `branch` and left `branch` at its immutable worktree base without advancing
/// `origin`.
pub(super) fn adoption_conflict_explains_tip_with(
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
            limit: Some(super::successor::SUCCESSOR_CHAIN_WINDOW),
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
pub(super) fn reservation_ended_in_blocked_adoption_conflict(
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

fn non_empty_string_array(value: Option<&Value>) -> Option<Vec<&str>> {
    let array = value?.as_array()?;
    if array.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(array.len());
    for item in array {
        let text = item.as_str().filter(|s| !s.is_empty())?;
        out.push(text);
    }
    Some(out)
}

fn read_only_git_bytes(
    env: &orbit_common::Env,
    workspace_path: &Path,
    args: &[&str],
) -> Result<Vec<u8>, OrbitError> {
    let output = run_git_bytes_within(env, workspace_path, args, GIT_LOCAL_TIMEOUT)?;
    if !output.status.success() {
        return Err(refuse(format!(
            "Git observation failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(output.stdout)
}

fn read_only_git_text(
    env: &orbit_common::Env,
    workspace_path: &Path,
    args: &[&str],
) -> Result<String, OrbitError> {
    let bytes = read_only_git_bytes(env, workspace_path, args)?;
    String::from_utf8(bytes).map_err(|_| refuse("Git observation returned non-UTF-8 output"))
}

fn read_worktree_dirty_paths(
    env: &orbit_common::Env,
    worktree: &Path,
) -> Result<Vec<String>, OrbitError> {
    let raw = read_only_git_bytes(
        env,
        worktree,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let status = String::from_utf8(raw)
        .map_err(|_| refuse("conflict worktree status names a non-UTF-8 path"))?;
    let mut records = status.split('\0').filter(|record| !record.is_empty());
    let mut paths = Vec::new();
    while let Some(record) = records.next() {
        let (Some(code), Some(path)) = (record.get(..2), record.get(3..)) else {
            return Err(refuse("conflict worktree status is unreadable"));
        };
        if code.contains('U') || code == "AA" || code == "DD" {
            return Err(refuse("conflict worktree has unmerged index entries"));
        }
        if code.contains(['R', 'C']) {
            records.next();
        }
        paths.push(path.to_string());
    }
    Ok(paths)
}

fn adopted_candidate_paths(
    repo_root: &Path,
    worktree_base: &str,
    source_sha: &str,
) -> Result<BTreeSet<String>, OrbitError> {
    let repo = git2::Repository::open(repo_root)
        .map_err(|error| refuse(format!("repository unavailable: {error}")))?;
    let base_oid = git2::Oid::from_str(worktree_base)
        .map_err(|error| refuse(format!("invalid worktree base sha: {error}")))?;
    let source_oid = git2::Oid::from_str(source_sha)
        .map_err(|error| refuse(format!("invalid adopted candidate sha: {error}")))?;
    let merge_base = repo.merge_base(base_oid, source_oid).map_err(|error| {
        refuse(format!(
            "blocked_adoption_conflict merge-base could not be resolved: {error}"
        ))
    })?;
    let mb_tree = repo
        .find_commit(merge_base)
        .and_then(|commit| commit.tree())
        .map_err(|error| refuse(format!("merge-base tree unavailable: {error}")))?;
    let source_tree = repo
        .find_commit(source_oid)
        .and_then(|commit| commit.tree())
        .map_err(|error| refuse(format!("adopted candidate tree unavailable: {error}")))?;
    let diff = repo
        .diff_tree_to_tree(Some(&mb_tree), Some(&source_tree), None)
        .map_err(|error| refuse(format!("adopted candidate diff unavailable: {error}")))?;
    let mut paths = BTreeSet::new();
    for delta in diff.deltas() {
        for file in [delta.old_file(), delta.new_file()] {
            if let Some(path) = file.path() {
                let text = path
                    .to_str()
                    .ok_or_else(|| refuse("adopted candidate diff names a non-UTF-8 path"))?;
                paths.insert(text.to_string());
            }
        }
    }
    Ok(paths)
}
