//! A newer interrupted run is acknowledged explicitly, never silently skipped.

use orbit_types::workflow::{SourceRepairSuccessor, is_claimed_run};

use super::*;
use crate::app::task;
use crate::app::task::FinalRecoveryOutcome;
use crate::app::task::RetainedCandidate;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

/// The newest runs carrying the task read to find every binding between the
/// source and the current one. A source older than this window is refused.
pub(super) const SUCCESSOR_CHAIN_WINDOW: usize = 64;

/// The candidate and publication checkpoints a newer execution must not hold.
pub(super) const PUBLICATION_KEYS: [&str; 4] = ["commit", "push", "pr_open", "landing_push"];

pub(super) fn repairable_published_source(
    rt: &Host,
    source: &JobRun,
    task: &str,
) -> Result<bool, OrbitError> {
    Ok(
        // A hold is terminal too. Explicit repair still has to prove the
        // run stopped and authenticate its publication.
        matches!(
                source.state,
                JobRunState::Cancelled | JobRunState::Held | JobRunState::Success
            )
                || (source.state == JobRunState::Failed
                    && matches!(
                        task::recorded_final_recovery(rt.stored(), task, &source.run_id)?,
                        Some(
                            FinalRecoveryOutcome::Requeued | FinalRecoveryOutcome::Escalated { .. }
                        )
                    ))
                // A final-recovery `resume` applied in place settles nothing on
                // the task either: the run it resumed failed again, and the
                // receipt it inherited keeps final recovery from running twice.
                || (source.state == JobRunState::Failed
                    && crate::app::run::read_run_state(rt.stored(), &source.run_id)?
                        .is_some_and(|state| {
                        super::inline_publication::resumed_in_place_publication(
                            source, &state, task,
                        )
                    }))
                // A resume's applied repair settles nothing on the task; its
                // stopped failure-hook publication is repairable only through
                // the authenticated owner lineage.
                || resumed_recovery(rt, source, task)?.is_some(),
    )
}

/// Acknowledge every binding newer than `source`, up to the task's
/// current one. Each must be a conclusively stopped owner-local
/// replacement that produced no candidate or publication; the digest
/// covers them all, so a later change to any member invalidates it.
pub(super) fn observe_source_successor(
    rt: &Run,
    source: &JobRun,
    task: &Task,
    admitted: Option<&str>,
) -> Result<SourceRepairSuccessor, OrbitError> {
    if !rt.stored().task_run_is_local(task) {
        return Err(refuse("newer task binding belongs to another machine"));
    }
    let id = task
        .job_run_id
        .as_deref()
        .ok_or_else(|| refuse("newer task binding missing"))?;
    let current = crate::app::run::get_job_run_backend(rt.stored(), id)?
        .ok_or_else(|| refuse("newer execution missing"))?;
    let mut members = vec![observe_successor_member(rt, source, task, &current)?];
    for older in successor_chain(rt.stored(), source, task, &current, admitted)? {
        members.push(observe_successor_member(rt, source, task, &older)?);
    }
    members.reverse();
    // A single successor keeps the digest bindings recorded before chains.
    let digest = match members.as_slice() {
        [only] => digest(only)?,
        chain => digest(&json!({ "chain": chain }))?,
    };
    Ok(SourceRepairSuccessor {
        run_id: id.into(),
        digest,
    })
}

/// Refuse if any delivery leaf run for `task_id` (other than `exclude`) is
/// still active or not conclusively stopped.
pub(super) fn refuse_active_task_deliveries(
    jobs: &orbit_runtime::JobRuns,
    task_id: &str,
    exclude: Option<&str>,
) -> Result<(), OrbitError> {
    let runs = jobs.list_job_runs_filtered(&JobRunQuery {
        task_id: Some(task_id.into()),
        limit: Some(SUCCESSOR_CHAIN_WINDOW),
        include_steps: false,
        ..Default::default()
    })?;
    for run in runs {
        if Some(run.run_id.as_str()) == exclude
            || !orbit_types::workflow::is_delivery_leaf_job_by_claimed_prefix(&run.job_id)
        {
            continue;
        }
        if !run.state.is_terminal()
            || run.finished_at.is_none()
            || run_owner_liveness(&run) != RunOwnerLiveness::Stopped
        {
            return Err(refuse(format!(
                "active or unstopped delivery run '{}' exists for this task",
                run.run_id
            )));
        }
    }
    Ok(())
}

/// Refuse if any delivery leaf run for `task_id` (other than `admitted`) was
/// recorded newer than `source` without being acknowledged by a successor or
/// retry lineage.
pub(super) fn refuse_unacknowledged_newer_deliveries(
    jobs: &orbit_runtime::JobRuns,
    source: &JobRun,
    task_id: &str,
    admitted: Option<&str>,
) -> Result<(), OrbitError> {
    let runs = jobs
        .list_job_runs_filtered(&JobRunQuery {
            task_id: Some(task_id.into()),
            limit: Some(SUCCESSOR_CHAIN_WINDOW + 1),
            include_steps: false,
            ..Default::default()
        })?
        .into_iter()
        .filter(|run| Some(run.run_id.as_str()) != admitted)
        .take(SUCCESSOR_CHAIN_WINDOW)
        .collect::<Vec<_>>();
    let Some(source_at) = runs.iter().position(|run| run.run_id == source.run_id) else {
        return Err(refuse(
            "newer executions exceed the bounded inspection window",
        ));
    };
    if runs[..source_at]
        .iter()
        .any(|run| orbit_types::workflow::is_delivery_leaf_job_by_claimed_prefix(&run.job_id))
    {
        return Err(refuse(
            "newer execution makes publication association ambiguous",
        ));
    }
    Ok(())
}

/// The bindings strictly between `source` and `current`, newest first,
/// from the task's bounded run history.
fn successor_chain(
    rt: &Stored,
    source: &JobRun,
    task: &Task,
    current: &JobRun,
    admitted: Option<&str>,
) -> Result<Vec<JobRun>, OrbitError> {
    let runs = rt
        .stores()
        .jobs()
        .list_job_runs_filtered(&JobRunQuery {
            task_id: Some(task.id.clone()),
            limit: Some(SUCCESSOR_CHAIN_WINDOW + 1),
            include_steps: false,
            ..Default::default()
        })?
        .into_iter()
        .filter(|run| Some(run.run_id.as_str()) != admitted)
        .take(SUCCESSOR_CHAIN_WINDOW)
        .collect::<Vec<_>>();
    let Some(source_at) = runs.iter().position(|run| run.run_id == source.run_id) else {
        return Err(refuse(
            "newer executions exceed the bounded inspection window",
        ));
    };
    let Some(current_at) = runs.iter().position(|run| run.run_id == current.run_id) else {
        return Err(refuse(
            "newer execution makes publication association ambiguous",
        ));
    };
    if current_at >= source_at
        || runs[..current_at]
            .iter()
            .any(|run| orbit_types::workflow::is_delivery_leaf_job_by_claimed_prefix(&run.job_id))
    {
        return Err(refuse(
            "newer execution makes publication association ambiguous",
        ));
    }
    runs[current_at + 1..source_at]
        .iter()
        // A run of a delivery leaf can bind the task. A gate or auto-dispatch
        // wrapper also carries the task, but its delivery child is the binding.
        .filter(|run| orbit_types::workflow::is_delivery_leaf_job_by_claimed_prefix(&run.job_id))
        .map(|run| {
            if run.created_at >= current.created_at {
                return Err(refuse(
                    "newer execution makes publication association ambiguous",
                ));
            }
            crate::app::run::get_job_run_backend(rt, &run.run_id)?
                .ok_or_else(|| refuse("newer execution missing"))
        })
        .collect()
}

/// One newer binding's acknowledged evidence, or the reason it cannot be
/// set aside.
pub(super) fn observe_successor_member(
    rt: &Run,
    source: &JobRun,
    task: &Task,
    successor: &JobRun,
) -> Result<Value, OrbitError> {
    let id = successor.run_id.as_str();
    if successor.created_at <= source.created_at
        || !matches!(
            successor.state,
            JobRunState::Cancelled | JobRunState::Failed | JobRunState::Held
        )
        || successor.finished_at.is_none()
        || run_owner_liveness(successor) != RunOwnerLiveness::Stopped
        || successor.job_id != orbit_types::workflow::TASK_PR_PIPELINE_JOB
        || successor.executed_on != source.executed_on
        || successor.input.as_ref().is_none_or(|i| {
            is_claimed_run(i) || carried_task_ids(i) != BTreeSet::from([task.id.clone()])
        })
        || rt
            .stored()
            .stores()
            .jobs()
            .local_pull_for_run(id)?
            .is_some()
    {
        return Err(refuse(
            "newer binding must be a conclusively stopped cancelled, failed or held owner-local replacement",
        ));
    }
    let failed = successor.state == JobRunState::Failed;
    let held = successor.state == JobRunState::Held;
    let pre_adoption = failed || held;
    let kind = if held { "held" } else { "failed" };
    // A failed run's outcome is settled only by its final recovery. A held
    // successor skips final recovery by design and is authenticated solely by
    // proving it stopped at or before candidate adoption without writing source.
    if failed
        && !matches!(
            task::recorded_final_recovery(rt.stored(), &task.id, id)?,
            Some(FinalRecoveryOutcome::Requeued | FinalRecoveryOutcome::Escalated { .. })
        )
    {
        return Err(refuse(
            "newer failed execution has no settled final recovery",
        ));
    }
    let state = crate::app::run::read_run_state(rt.stored(), id)?
        .ok_or_else(|| refuse("newer checkpoints missing"))?;
    if failed && super::adoption_conflict::is_blocked_adoption_conflict_handoff(&state) {
        let definition = source_repair_definition(rt.host(), successor)?;
        super::adoption_conflict::authenticate_blocked_adoption_conflict(
            rt.host().stored(),
            successor,
            task,
            &state,
            &definition,
            false,
        )?;
        return Ok(json!({"run":successor,"checkpoints":state,"definition":definition}));
    }
    // No candidate produced by another attempt may be discarded to select an
    // older head. Even failed/partial publication is an unknown outcome.
    if state.run_id != id
            || state.job_id != successor.job_id
            || PUBLICATION_KEYS
                .iter()
                .any(|k| state.pipeline.get(k).is_some_and(|v| !v.is_null()))
            || successor
                .steps
                .iter()
                .any(|s| PUBLICATION_KEYS.contains(&s.target_id.as_str()))
            // A failure handoff commits and publishes whatever the run left;
            // only its recorded no-candidate outcome published nothing.
            || (pre_adoption
                && state
                    .failure_activity_checkpoint
                    .as_ref()
                    .is_some_and(|c| c.output["decision"] != "no_candidate"))
    {
        return Err(refuse(
            "newer execution has candidate/publication evidence; reconcile it explicitly",
        ));
    }
    let definition = source_repair_definition(rt.host(), successor)?;
    let protected = definition
        .steps
        .iter()
        .enumerate()
        .filter(|(_, step)| {
            matches!(&step.body, JobV2StepBody::Target(t) if matches!(&t.spec,
                ActivityV2Spec::Deterministic(s)
                    if ["git_commit", "git_push", "pr_open"].contains(&s.action.as_str())))
        })
        .map(|(index, step)| (index as u32, step.id.as_str()))
        .collect::<Vec<_>>();
    if protected
        .iter()
        .any(|(index, _)| state.step_states.contains_key(index))
    {
        return Err(refuse(
            "newer execution reached a candidate/publication action",
        ));
    }
    // A failed or held replacement is set aside only when it stopped at or
    // before candidate adoption: anything later may have produced source.
    let before_adoption = if pre_adoption {
        let adoption = definition
            .steps
            .iter()
            .position(|step| {
                matches!(&step.body, JobV2StepBody::Target(t) if matches!(&t.spec,
                        ActivityV2Spec::Deterministic(s) if s.action == "candidate_resume"))
            })
            .ok_or_else(|| refuse(format!("newer {kind} execution has no adoption boundary")))?;
        let adoption_id = definition.steps[adoption].id.as_str();
        // Step rows are keyed by step id; a worker's job-level diagnostic
        // row names the job instead.
        let later = definition.steps[adoption + 1..]
            .iter()
            .map(|step| step.id.as_str())
            .collect::<BTreeSet<_>>();
        if state
            .step_states
            .keys()
            .any(|index| *index as usize > adoption)
            || state.step_states.get(&(adoption as u32)) == Some(&JobRunState::Success)
            || state
                .pipeline
                .get(adoption_id)
                .is_some_and(|v| !v.is_null())
            || successor.steps.iter().any(|s| {
                later.contains(s.target_id.as_str())
                    || (s.target_id.as_str() == adoption_id && s.state == JobRunState::Success)
            })
        {
            return Err(refuse(format!(
                "newer {kind} execution passed candidate adoption; resume or discard its candidate explicitly"
            )));
        }
        Some(
            definition.steps[..=adoption]
                .iter()
                .map(|step| step.id.as_str())
                .collect::<BTreeSet<_>>(),
        )
    } else {
        None
    };
    // A crash can precede checkpointing. Host step-start audit rows are
    // therefore evidence of a possible write even when no output exists.
    let rows = crate::runtime::list_v2_audit_events(
        rt.stored(),
        orbit_store::contract::V2AuditEventFilter {
            workspace_id: rt.base().workspace_id()?,
            run_id: Some(id.into()),
            source: Some("v2_envelope".into()),
            body_kinds: vec!["step_started".into()],
            limit: Some(257),
            ..Default::default()
        },
    )?;
    if rows.len() > 256 {
        return Err(refuse(
            "newer execution audit exceeds the bounded inspection window",
        ));
    }
    for row in rows {
        let event: orbit_types::workflow::activity_job::V2AuditEvent =
            serde_json::from_str(&row.payload_json)
                .map_err(|e| refuse(format!("newer execution audit is unreadable: {e}")))?;
        if let orbit_types::workflow::activity_job::V2AuditEventKind::StepStarted { step_id } =
            event.kind
        {
            if protected.iter().any(|(_, id)| *id == step_id) {
                return Err(refuse(
                    "newer execution may have written a candidate before checkpointing; reconcile its outcome",
                ));
            }
            // Nested and later steps all start after adoption.
            if before_adoption
                .as_ref()
                .is_some_and(|steps| !steps.contains(step_id.as_str()))
            {
                return Err(refuse(format!(
                    "newer {kind} execution may have started implementation before checkpointing; resume or discard its candidate explicitly"
                )));
            }
        }
    }
    // Work a failed or held run left uncommitted is a resume candidate.
    if pre_adoption {
        match task::retained_candidate(rt, task, Some(id), Some(successor)) {
            RetainedCandidate::Present {
                changed_paths: Ok(paths),
                ..
            } if paths.is_empty() => {}
            RetainedCandidate::Absent { .. } => {}
            RetainedCandidate::Present { .. } => {
                return Err(refuse(format!(
                    "newer {kind} execution left uncommitted work; resume or discard its candidate explicitly"
                )));
            }
        }
    }
    Ok(json!({"run":successor,"checkpoints":state,"definition":definition}))
}

pub(super) fn source_successor_unchanged(
    rt: &Run,
    binding: &SourceRepairBinding,
    admitted_run_id: &str,
) -> Result<bool, OrbitError> {
    let Some(expected) = &binding.superseded else {
        return Ok(true);
    };
    let source = crate::app::run::get_job_run_backend(rt.stored(), &binding.source_run_id)?
        .ok_or_else(|| refuse("source disappeared"))?;
    let mut task = task::get_task(rt.stored(), &binding.task_id)?;
    task.job_run_id = Some(expected.run_id.clone());
    let state = crate::app::run::read_run_state(rt.stored(), &source.run_id)?
        .ok_or_else(|| refuse("source checkpoints disappeared"))?;
    if source.state == JobRunState::Failed && inline_publication::kept_inline_publication(&state) {
        return Ok(observe_inline_repair_lineage(
            rt,
            &source,
            &task,
            Some(admitted_run_id),
            binding.retained_patch.is_some(),
        )? == *expected);
    }
    Ok(observe_source_successor(rt, &source, &task, Some(admitted_run_id))? == *expected)
}
