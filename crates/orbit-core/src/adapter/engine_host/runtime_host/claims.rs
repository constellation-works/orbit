//! Claimed-leaf admission, execution context and durable handoffs.

use orbit_common::OrbitError;
use orbit_engine::TaskActivityUpdate;
use orbit_types::task::{ContextWideningStep, Task, TaskStatus};

use crate::OrbitRuntime;
use crate::app::task;
use crate::runtime::Host;
use crate::runtime::Stored;

pub(super) fn admit_task_for_workflow(
    runtime: &OrbitRuntime,
    task_id: &str,
    workflow: &str,
) -> Result<Task, OrbitError> {
    if let Some(claimed) = runtime.role().claimed_task() {
        if task_id != claimed {
            return Err(OrbitError::PolicyDenied(format!(
                "worker task binding mismatch: this leaf is bound to '{claimed}', {workflow} \
                 requested '{task_id}'"
            )));
        }
        let task: Task = task::get_task(runtime.stored(), task_id)?;
        if task.status != TaskStatus::InProgress {
            return Err(OrbitError::PolicyDenied(format!(
                "claimed task '{task_id}' is '{}' on the owner; only an admitted \
                 in-progress claim may build a worktree",
                task.status
            )));
        }
        return Ok(task);
    }
    task::admit_task_for_workflow_as_system(runtime, task_id, workflow)
}

pub(super) fn update_task_from_activity(
    runtime: &OrbitRuntime,
    task_id: &str,
    update: TaskActivityUpdate,
) -> Result<Task, OrbitError> {
    if let Some(owner) = runtime.run().claim_owner() {
        if update.status == TaskStatus::Done {
            let task = task::get_task(runtime.stored(), task_id)?;
            crate::app::task::ensure_post_deploy_criteria_met(runtime.stored(), &task)?;
            crate::app::task::ensure_completion_run_stopped(
                runtime,
                &task,
                None,
                update.calling_run_id.as_deref(),
            )?;
        }
        owner.host_call("orbit.task.update", serde_json::json!({
            "id": task_id,
            "_worker_update": orbit_store::contract::ClaimWorkerUpdate {
                status: Some(update.status), expected_status: Some(update.expected_status),
                status_note: update.note,
                evidence: orbit_store::contract::ClaimEvidence {review_settlement: None, summary: update.execution_summary, comment: update.comment, artifacts: vec![], provider_unavailable: None, baseline_red: None, final_recovery: None, failure: None, evidence_hold: None, held_pull_request: None, forge_hold: None, claimed_review: None, crew: None, crew_model: None, leaf_run: None},
                ..Default::default()
            }
        }))?;
        return task::get_task(runtime.stored(), task_id);
    }
    task::update_task_from_activity(runtime, task_id, update)
}

pub(super) fn claim_execution_context(
    runtime: &OrbitRuntime,
) -> Result<orbit_engine::ClaimExecutionContext, OrbitError> {
    let leaf = crate::app::run::current_claimed_leaf(runtime)?;
    let ship = &leaf.admission.request.ship;
    Ok(orbit_engine::ClaimExecutionContext {
        footprint: leaf.claim.footprint.clone(),
        workspace_id: leaf.binding.owner_workspace_id.clone(),
        task_id: leaf.claim.task_id.clone(),
        claim_id: leaf.claim.claim_id.clone(),
        machine_id: leaf.claim.executed_on.machine_id.clone(),
        run_id: leaf.binding.bound_run_id.clone(),
        ship_mode: ship.mode.clone(),
        base_branch: ship.base_branch.clone(),
        landing_branch: ship.landing_branch.clone(),
        // The owner's list its admission captured [ORB-15622]. The owner
        // still re-derives its own requirements when it accepts the
        // handoff, so a list changed since admission produces evidence
        // the owner refuses, which is the fail-closed direction.
        required_commands: crate::app::run::claim_validation_gates(
            runtime.base(),
            Ok(leaf.owner_gates()),
        )
        .gates
        .required_validation_commands,
    })
}

pub(super) fn record_claim_handoff(
    runtime: &OrbitRuntime,
    handoff: &orbit_types::workflow::handoff::TaskHandoff,
) -> Result<(), OrbitError> {
    let leaf = crate::app::run::current_claimed_leaf(runtime)?;
    if handoff.task_id != leaf.claim.task_id
        || handoff.claim_id != leaf.claim.claim_id
        || handoff.run_id != leaf.binding.bound_run_id
        || handoff.machine_id != leaf.claim.executed_on.machine_id
        || handoff.workspace_id != leaf.binding.owner_workspace_id
    {
        return Err(OrbitError::PolicyDenied(
            "handoff identity does not match this claim's trusted binding".into(),
        ));
    }
    // Durable before any owner call: a disconnect here leaves exactly one
    // immutable settlement for the drain to retry idempotently.
    runtime.stores().jobs().mutate_local_pull(
        &leaf.admission.destination,
        &leaf.admission.request.request_id,
        &orbit_store::contract::LocalPullMutation::Settle(Box::new(
            orbit_store::contract::ClaimMutation::AcceptHandoff(handoff.clone()),
        )),
    )?;
    Ok(())
}

pub(super) fn kept_claim_candidate(
    runtime: &Stored,
    task_id: &str,
) -> Result<Option<orbit_store::contract::KeptClaimCandidate>, OrbitError> {
    // Without an identity this host is no machine a candidate lives on,
    // so only a durable one is offered.
    runtime.stores().tasks().kept_claim_candidate(
        task_id,
        runtime.automation_machine_identity().unwrap_or_default(),
    )
}

pub(super) fn widen_task_context_files(
    runtime: &Stored,
    task_id: &str,
    run_id: &str,
    step: ContextWideningStep,
    activity: &str,
    paths: &[String],
) -> Result<Vec<String>, OrbitError> {
    // A claimed leaf cannot write the owner's task; the owner widens the
    // declaration when it accepts the handoff.
    if runtime.task().held_by_owner() {
        return Ok(Vec::new());
    }
    task::widen_context_files_for_paths(runtime, task_id, run_id, step, activity, paths)
}

pub(super) fn insert_job_run(
    runtime: &Host,
    job_id: &str,
    attempt: u32,
    scheduled_at: chrono::DateTime<chrono::Utc>,
    input: Option<serde_json::Value>,
    retry_source_run_id: Option<String>,
) -> Result<orbit_types::workflow::JobRun, OrbitError> {
    let mut trigger = orbit_types::workflow::JobRunTrigger::cli();
    crate::app::run::stamp_run_starter(&mut trigger, || runtime.local_record_actor());
    runtime
        .stored()
        .stores()
        .jobs()
        .with_submission_trigger(trigger)
        .insert_job_run(job_id, attempt, scheduled_at, input, retry_source_run_id)
}

pub(super) fn mark_job_run_running(
    runtime: &Stored,
    run_id: &str,
    started_at: chrono::DateTime<chrono::Utc>,
    pid: u32,
) -> Result<orbit_types::workflow::JobRunStartOutcome, OrbitError> {
    runtime
        .stores()
        .jobs()
        .mark_job_run_running(run_id, started_at, pid)
}

pub(super) fn complete_job_run_step(
    runtime: &Stored,
    run_id: &str,
    params: &orbit_store::contract::JobRunStepParams,
) -> Result<bool, OrbitError> {
    runtime
        .stores()
        .jobs()
        .complete_job_run_step(run_id, params)
}

pub(super) fn finalize_job_run(
    runtime: &OrbitRuntime,
    run_id: &str,
    state: orbit_types::workflow::JobRunState,
    finished_at: chrono::DateTime<chrono::Utc>,
    duration_ms: Option<u64>,
) -> Result<bool, OrbitError> {
    crate::app::run::finalize_job_run_with_reservation_cleanup(
        runtime,
        run_id,
        state,
        finished_at,
        duration_ms,
        orbit_store::contract::TaskReservationReleaseReason::RunTerminal,
    )
}

pub(super) fn get_job_run(
    runtime: &OrbitRuntime,
    run_id: &str,
) -> Result<Option<orbit_types::workflow::JobRun>, OrbitError> {
    match crate::app::run::show_job_run(runtime, run_id) {
        Ok(run) => Ok(Some(run)),
        Err(OrbitError::NotFound {
            kind: orbit_common::NotFoundKind::JobRun,
            ..
        }) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn read_run_state(
    runtime: &Stored,
    run_id: &str,
) -> Result<Option<orbit_types::workflow::PipelineState>, OrbitError> {
    runtime.stores().jobs().read_run_state(run_id)
}

pub(super) fn write_run_state(
    runtime: &Stored,
    run_id: &str,
    state: &orbit_types::workflow::PipelineState,
) -> Result<(), OrbitError> {
    runtime.stores().jobs().write_run_state(run_id, state)
}

pub(super) fn record_direct_landing(
    runtime: &OrbitRuntime,
    request: &orbit_types::workflow::automation::DirectLandingRequest,
) -> Result<(), OrbitError> {
    crate::app::codebase::record_direct_landing_diff_stats(runtime, request);
    Ok(())
}
