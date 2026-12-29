//! Operator-initiated closure, fenced against new admissions while workers stop.

use orbit_common::fs::io::{FileLockGuard, try_acquire_exclusive_file_lock};
use orbit_common::observability::audit_id::audit_execution_id;
use orbit_store::contract::{ClaimInspection, ClaimInvocation, ClaimMutation, JobRunQuery};
use orbit_types::task::{OPERATOR_TASK_CLOSED_EVENT, TaskHistoryEntry};
use orbit_types::workflow::{JobRunState, is_drain_job};
use serde::Deserialize;
use serde_json::{Value, json};

use super::*;
use crate::app::port::TaskJob;
use crate::app::port::TaskNotice;
use crate::app::task::what_landed::{TaskLanding, observe_for_done};
use crate::app::task::{self, TaskDispatchPort, TaskNoticePort, TaskRunReadPort};
use crate::runtime::run_input::carried_task_ids;
use crate::runtime::{Run, Stored};

/// One explicit dashboard closure. An absent confirmation previews the runs;
/// a present list authorizes only those still active when the owner rechecks.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DashboardClose {
    /// Status displayed when the operator initiated closure.
    pub expected_status: TaskStatus,
    /// Requested terminal status.
    pub status: TaskStatus,
    /// Allow an off-table archive or rejection.
    #[serde(default)]
    pub force: bool,
    /// The operator is approving a task already in review.
    #[serde(default)]
    pub review_approval: bool,
    /// Optional note for the task history.
    pub note: Option<String>,
    /// Completion evidence supplied by the operator.
    pub execution_summary: Option<String>,
    /// IDs shown in the confirmation. An empty list authorizes no stops.
    pub confirmed_runs: Option<Vec<String>>,
    /// The landing status shown in the confirmation (`nothing` or `unknown`),
    /// when the operator closes the task although no landing is known.
    pub confirmed_landing: Option<String>,
}

/// A further condition of a close, given the task and what landed for it.
pub(super) type CloseAdmission<'a> =
    dyn Fn(&Task, Option<&TaskLanding>) -> Result<(), OrbitError> + 'a;

fn close_lock_path(rt: &Stored, id: &str) -> Result<std::path::PathBuf, OrbitError> {
    Ok(rt
        .base()
        .global_root()
        .join("state")
        .join("task-closures")
        .join(rt.base().workspace_id()?)
        .join(format!("{}.lock", blake3::hash(id.as_bytes()).to_hex())))
}

fn try_close_lock(rt: &Stored, id: &str) -> Result<Option<FileLockGuard>, OrbitError> {
    try_acquire_exclusive_file_lock(&close_lock_path(rt, id)?, "task closure")
        .map_err(OrbitError::from)
}

/// Admission probes this lock without waiting. The closer takes it under the
/// task write lock, then drops that inner lock before stopping any workers.
pub(crate) fn task_close_in_progress(rt: &Stored, id: &str) -> Result<bool, OrbitError> {
    Ok(close_lock_path(rt, id)?.try_exists()? && try_close_lock(rt, id)?.is_none())
}

pub(crate) fn ensure_task_not_closing(rt: &Stored, id: &str) -> Result<(), OrbitError> {
    if task_close_in_progress(rt, id)? {
        return Err(OrbitError::InvalidInput(
            "This task is closing. Refresh to see the outcome before trying again.".into(),
        ));
    }
    Ok(())
}

fn close_runs(rt: &Stored, task: &Task) -> Result<Vec<String>, OrbitError> {
    let store = rt.stores().jobs();
    let mut runs = store.list_job_runs_filtered(&JobRunQuery {
        task_id: Some(task.id.clone()),
        states: vec![
            JobRunState::Pending,
            JobRunState::Running,
            JobRunState::Retrying,
        ],
        include_steps: false,
        ..Default::default()
    })?;
    if rt.task_run_is_local(task)
        && let Some(id) = task.job_run_id.as_deref()
        && !runs.iter().any(|run| run.run_id == id)
        && let Some(run) = store.get_job_run(id)?
        && !run.state.is_terminal()
    {
        runs.push(run);
    }
    let mut ids = Vec::new();
    for run in runs {
        if is_drain_job(&run.job_id) || run.job_id == orbit_types::task::ACT_COUNCIL_JOB {
            continue;
        }
        let carried = run.input.as_ref().map(carried_task_ids);
        if !carried.is_some_and(|ids| ids.len() == 1 && ids.contains(&task.id)) {
            return Err(OrbitError::InvalidInput(format!(
                "Run {} has shared or unverified task ownership. Resolve that run before closing this task.",
                run.run_id
            )));
        }
        ids.push(run.run_id);
    }
    ids.sort();
    Ok(ids)
}

/// The unsettled claim this machine holds on `task` and may close with it. A
/// claim another machine holds refuses with what the owner recorded about it.
fn local_claim_for_close(
    rt: &Run,
    task: &Task,
    target: TaskStatus,
    merge: Option<&task::ObservedHandoffMerge>,
) -> Result<Option<ClaimInspection>, OrbitError> {
    let Some(claim) = task::inspect_task_execution_claims(rt.stored(), &task.id)?
        .into_iter()
        .find(|entry| entry.claim.phase.protects_footprint())
    else {
        return Ok(None);
    };
    if claim.unresolved_merge_intent.is_some() {
        return Err(OrbitError::InvalidInput(
            "This claim has an unresolved merge. Reconcile its landing before closing the task."
                .into(),
        ));
    }
    let bound = claim.bound_run.as_ref().filter(|bound| {
        rt.stored().automation_machine_identity() == Some(bound.machine_id.as_str())
    });
    let Some(bound) = bound else {
        return Err(task::foreign_claim_close_refusal(
            rt.stored(),
            task,
            &claim,
            target,
            merge,
        ));
    };
    let Some(run) = TaskJob(rt).stored_job_run(&bound.run_id)? else {
        return Err(OrbitError::InvalidInput(
            "The claim's bound run is unavailable. Recover the claim before retrying closure."
                .into(),
        ));
    };
    if !run.input.as_ref().is_some_and(|input| {
        let ids = carried_task_ids(input);
        ids.len() == 1 && ids.contains(&task.id)
    }) {
        return Err(OrbitError::InvalidInput(
            "Check the claim's run ownership before retrying closure.".into(),
        ));
    }
    Ok(Some(claim))
}

fn read_close_task(rt: &Stored, id: &str, expected: TaskStatus) -> Result<Task, OrbitError> {
    let task = task::get_task(rt, id)?;
    if task.status != expected {
        return Err(OrbitError::InvalidInput(
            "The task status changed. Refresh the task before closing it.".into(),
        ));
    }
    Ok(task)
}

fn validate_close(
    rt: &Run,
    task: &Task,
    request: &DashboardClose,
    params: &TaskUpdateParams,
    stopping: &[String],
) -> Result<(), OrbitError> {
    let target = request.status;
    if request.force && target == TaskStatus::Done {
        return Err(OrbitError::InvalidInput(
            "Marking a task done requires its normal completion evidence.".into(),
        ));
    }
    let human_crew =
        !task.status.is_terminal() && rt.host().human_crew(task.crew.as_deref()).is_some();
    if request.review_approval && (task.status != TaskStatus::Review || target != TaskStatus::Done)
    {
        return Err(OrbitError::InvalidInput(
            "Approval requires a task in review.".into(),
        ));
    }
    if target == TaskStatus::Done {
        super::guard_open_approval_decision(rt, task)?;
        super::ensure_completion_gates(rt.stored(), task)?;
        if request.review_approval {
            return super::lifecycle::ensure_completion_run_stopped_except(
                rt, task, None, None, stopping,
            );
        }
        if human_crew && stopping.is_empty() {
            return super::ensure_completion_run_stopped(rt, task, None, None);
        }
    }
    if request.force || (human_crew && target != TaskStatus::Done) {
        return Ok(());
    }
    super::lifecycle::ensure_status_change_allowed_after_stopping(
        rt, task, params, target, stopping,
    )
}

pub(in crate::app::task) fn close_from_dashboard(
    rt: &Run,
    id: &str,
    request: DashboardClose,
    actor: &str,
) -> Result<Value, OrbitError> {
    close_admitted(rt, id, request, actor, &|_, _| Ok(()))
}

/// [`close_from_dashboard`] with one more condition. `admit` reads the task and
/// what landed for it under the task lock, before the preview's checks and
/// again before the write.
pub(super) fn close_admitted(
    rt: &Run,
    id: &str,
    request: DashboardClose,
    actor: &str,
    admit: &CloseAdmission<'_>,
) -> Result<Value, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    if !request.status.is_terminal() {
        return Err(OrbitError::InvalidInput(
            "A task can be closed as archived, rejected, or done.".into(),
        ));
    }
    let params = TaskUpdateParams {
        execution_summary: request.execution_summary.as_deref().map(redact_all),
        status: Some(request.status),
        ..Default::default()
    };
    // A foreign handoff's merge is read from the forge before the task lock.
    let merge = task::observe_foreign_handoff_merge(rt, id)?;
    // So is what landed, for the question a close from review as done asks.
    let landing = observe_for_done(rt, id, Some(request.status))?;
    let (lock, runs, claim) = task::with_task_comment_write_locked(rt.stored(), id, || {
        let lock = if request.confirmed_runs.is_some() {
            Some(try_close_lock(rt.stored(), id)?.ok_or_else(|| {
                OrbitError::InvalidInput(
                    "This task is already closing. Refresh to see the outcome.".into(),
                )
            })?)
        } else {
            ensure_task_not_closing(rt.stored(), id)?;
            None
        };
        let task = read_close_task(rt.stored(), id, request.expected_status)?;
        admit(&task, landing.as_ref())?;
        if landing.is_none()
            && task.status == TaskStatus::Review
            && request.status == TaskStatus::Done
        {
            return Err(OrbitError::InvalidInput(
                "The task status changed. Refresh the task before closing it.".into(),
            ));
        }
        let claim = local_claim_for_close(rt, &task, request.status, merge.as_ref())?;
        if claim.is_some() && request.execution_summary.is_some() {
            return Err(OrbitError::InvalidInput(
                "Save completion evidence on the task after its claim settles, then retry closure."
                    .into(),
            ));
        }
        let runs = close_runs(rt.stored(), &task)?;
        validate_close(rt, &task, &request, &params, &runs)?;
        Ok((lock, runs, claim))
    })?;
    let Some(confirmed) = &request.confirmed_runs else {
        let mut preview = json!({ "active_runs": runs });
        if let Some(landing) = &landing {
            preview["landing"] =
                json!({ "status": landing.status(), "detail": landing.question() });
        }
        return Ok(preview);
    };
    if runs.iter().any(|run| !confirmed.contains(run)) {
        return Err(OrbitError::InvalidInput(
            "The active runs changed. Refresh and confirm the new run list.".into(),
        ));
    }
    let landing_question = landing.as_ref().and_then(TaskLanding::question);
    if let (Some(landing), Some(question)) = (&landing, &landing_question)
        && request.confirmed_landing.as_deref() != Some(landing.status())
    {
        return Err(OrbitError::InvalidInput(format!(
            "{question} Refresh and confirm that you want to close the task."
        )));
    }

    let mut stopped = 0;
    let mut failures = Vec::new();
    let reason = format!("Operator requested task closure as {}", request.status);
    for run in &runs {
        match TaskJob(rt).cancel_for_task_close(run, actor, &reason) {
            Ok(true) => stopped += 1,
            Ok(false) => {}
            Err(error) => failures.push(format!("{run}: {error}")),
        }
    }
    if !failures.is_empty() {
        return Err(OrbitError::InvalidInput(format!(
            "Task closure stopped {stopped} of {} active runs and did not apply the requested status. Refresh the runs and retry closure. Cancellation errors: {}",
            runs.len(),
            failures.join("; ")
        )));
    }

    let note = request
        .note
        .as_deref()
        .map(str::trim)
        .filter(|note| !note.is_empty())
        .map(redact_all);
    let validate_stopped = |params: &TaskUpdateParams| {
        let task = read_close_task(rt.stored(), id, request.expected_status)?;
        admit(&task, landing.as_ref())?;
        if !close_runs(rt.stored(), &task)?.is_empty() {
            return Err(OrbitError::InvalidInput(
                "A run is still active. Refresh and retry task closure.".into(),
            ));
        }
        validate_close(rt, &task, &request, params, &[])?;
        Ok(task)
    };
    let mut outcome = format!(
        "Operator closed the task as {}. Cancelled {stopped} runs. {} finished before cancellation.",
        request.status,
        runs.len() - stopped
    );
    if let Some(question) = landing_question {
        outcome.push_str(&format!(
            " The operator was asked and confirmed: {question}"
        ));
    }
    let updated = if let Some(claim) = claim {
        let reason = note
            .as_deref()
            .map_or_else(|| outcome.clone(), |note| format!("{outcome} {note}"));
        close_owned_claim(rt, id, request.status, actor, claim, reason, || {
            validate_stopped(&params).map(|_| ())
        })?;
        task::get_task(rt.stored(), id)?
    } else {
        task::with_task_write_locked(rt.stored(), id, || {
            let task = validate_stopped(&params)?;
            let human_crew =
                !task.status.is_terminal() && rt.host().human_crew(task.crew.as_deref()).is_some();
            rt.stored().stores().task_records().update(
                id,
                StoreTaskUpdateParams {
                    actor: actor.to_string(),
                    implemented_by: request
                        .review_approval
                        .then(|| implementation_label(&task, actor, None))
                        .flatten()
                        .map(Some),
                    status_event: if request.review_approval {
                        Some("review_approved".into())
                    } else {
                        (request.force || human_crew).then(|| super::FORCED_STATUS_EVENT.into())
                    },
                    status_note: note.clone(),
                    append_history: vec![
                        TaskHistoryEntry::new(
                            chrono::Utc::now(),
                            actor,
                            OPERATOR_TASK_CLOSED_EVENT,
                        )
                        .with_note(Some(outcome)),
                    ],
                    expected_status: Some(vec![task.status]),
                    answers_reopening: true,
                    ..StoreTaskUpdateParams::from(params)
                },
            )
        })?
    };
    drop(lock);
    TaskNotice(rt.stored()).close_resident_status_line_for_ended_mandate(id);
    task::record_resolves_side_effects(rt, request.expected_status, &updated);
    task::close_task_prs_after_transition(
        rt.host(),
        request.expected_status,
        &updated,
        note.as_deref(),
    );
    Ok(json!({ "status": updated.status, "cancelled_runs": stopped }))
}

// Use the owner's existing observed-claim compare-and-set. The terminal
// status, revocation and reservation release then share the same commit.
fn close_owned_claim(
    rt: &Run,
    id: &str,
    status: TaskStatus,
    actor: &str,
    claim: ClaimInspection,
    reason: String,
    validate_stopped: impl Fn() -> Result<(), OrbitError>,
) -> Result<(), OrbitError> {
    let bound = claim
        .bound_run
        .ok_or_else(|| OrbitError::InvalidInput("The claim has no verified bound run.".into()))?;
    let jobs = TaskJob(rt);
    if !jobs
        .stored_job_run(&bound.run_id)?
        .is_some_and(|run| run.state.is_terminal() && jobs.run_owner_stopped(&run))
    {
        return Err(OrbitError::InvalidInput(
            "Wait for the claimed worker to stop, then refresh and retry closure.".into(),
        ));
    }
    let context = ClaimInvocation::trusted_operator(id.into(), claim.claim.claim_id, actor.into());
    task::mutate_execution_claim_guarded(
        rt.host(),
        Some(&context),
        &audit_execution_id("task-close"),
        &ClaimMutation::Recover {
            status,
            reason,
            expected_phase: claim.claim.phase,
            observed_updated_at: Some(claim.updated_at),
        },
        validate_stopped,
    )?;
    Ok(())
}
