//! The task lifecycle: which status changes are legal, and what each one
//! requires before it may be written.
//!
//! [ORB-12245] `orbit.task.update` used to be a free status setter. Any agent
//! could move a `proposed` task straight to `done` — no plan, no run, no
//! review — and move it back again, while `task.start` and the delivery
//! pipeline enforced real rules on the paths Orbit itself drives. The rules
//! now live here, and every attributed surface (the CLI `task update`, the
//! dashboard, and the registered `orbit.task.update` tool) routes its status
//! changes through them.

use orbit_common::OrbitError;
use orbit_store::contract::JobRunQuery;
use orbit_types::task::{Task, TaskStatus};
use orbit_types::workflow::JobRunState;
use std::collections::HashSet;

use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::current_task_write_provenance;
use crate::app::task::is_automation_actor;
use crate::app::task::{TaskRunReadPort, TaskUpdateParams};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::context::ActorKind;
use crate::runtime::run_input::recorded_task_ids;

/// Status event recorded when Orbit settles a task to `done` from its delivery
/// pull request merged outside Orbit (`external_merge`). Like the delivery
/// pipeline's own completion, the settlement is not an edge of the table
/// below: the forge's merge, not a caller's claim, is its evidence.
pub use orbit_types::workflow::handoff::EXTERNAL_MERGE_SETTLED_EVENT;

const UNAUTHORED_TASK_PLAN_PLACEHOLDER: &str = "To be authored by executing agent at start time.";

/// Status event recorded when a human overrides the lifecycle table from the
/// bare CLI or the dashboard, so an audit can tell a governed transition from
/// an override. An operator's move of a human crew's task records it too, with
/// [`HUMAN_CREW_BYPASS_NOTE`] naming why no `--force` was needed.
pub(crate) const FORCED_STATUS_EVENT: &str = "forced";

/// Opens the note of the `forced` entry recorded when an operator moves a human
/// crew's task without the lifecycle gates; the crew name follows.
pub(crate) const HUMAN_CREW_BYPASS_NOTE: &str = "human-crew bypass: task is assigned to human crew";

/// Statuses a deliberate claim recovery may choose, before the lifecycle
/// table narrows them to the task's current status. Recovery fences the
/// claimed attempt, so it never leaves the task `in-progress` (no run would
/// own it) and never returns it to `proposed`.
const CLAIM_RECOVERY_STATUSES: [TaskStatus; 7] = [
    TaskStatus::Blocked,
    TaskStatus::Backlog,
    TaskStatus::Review,
    TaskStatus::Done,
    TaskStatus::Archived,
    TaskStatus::Rejected,
    TaskStatus::Someday,
];

/// Recovery guidance shown when a status change is refused because a local run
/// still owns the task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunOwnershipRecovery {
    /// Human CLI / dashboard surfaces that accept `--force` / `force: true`.
    ForceAvailable,
    /// Agent, MCP, and tool surfaces (`orbit.task.update` has no `force`).
    WaitOrAskOperator,
}

/// Choose run-ownership refusal recovery for the current caller and surface.
///
/// Only human CLI and dashboard (`TaskWriteSurface::Web`) callers without an
/// agent identity or envelope can pass `--force`; MCP (`TaskWriteSurface::Mcp`),
/// attributed agent callers, and agent envelopes cannot.
pub(crate) fn run_ownership_recovery_for_caller(
    actor_kind: ActorKind,
    operator_authority: bool,
    canonical_agent: Option<&str>,
    canonical_model: Option<&str>,
) -> RunOwnershipRecovery {
    let surface = current_task_write_provenance().and_then(|provenance| provenance.surface);
    if surface == Some(orbit_types::task::TaskWriteSurface::Mcp) {
        return RunOwnershipRecovery::WaitOrAskOperator;
    }
    let agent_declared = canonical_agent.is_some()
        || canonical_model.is_some()
        || actor_kind == ActorKind::Agent
        || orbit_common::governance::authorization::agent_context_declared(
            &orbit_common::Env::capture(),
        );
    if agent_declared {
        return RunOwnershipRecovery::WaitOrAskOperator;
    }
    if operator_authority || surface == Some(orbit_types::task::TaskWriteSurface::Web) {
        RunOwnershipRecovery::ForceAvailable
    } else {
        RunOwnershipRecovery::WaitOrAskOperator
    }
}

/// Choose run-ownership refusal recovery for a caller whose identity was
/// resolved by a guarded lifecycle write.
pub(crate) fn run_ownership_recovery_for_identity(
    actor_kind: ActorKind,
    canonical_agent: Option<&str>,
    canonical_model: Option<&str>,
    effective_label: &str,
) -> RunOwnershipRecovery {
    let operator_authority = canonical_agent.is_none()
        && canonical_model.is_none()
        && actor_kind == ActorKind::Human
        && !is_automation_actor(effective_label);
    run_ownership_recovery_for_caller(
        actor_kind,
        operator_authority,
        canonical_agent,
        canonical_model,
    )
}

/// Refuse an ordinary surface's status change while a local run owns the
/// task. Call under the task write lock, before recording any field edits.
/// The run's submitted selection is authoritative even when admission has
/// not yet bound `task.job_run_id`, and local runs need no execution claim.
pub(crate) fn ensure_status_change_not_run_owned(
    runtime: &Stored,
    id: &str,
    recovery: RunOwnershipRecovery,
) -> Result<(), OrbitError> {
    if let Some((run_id, state)) = live_local_run_owning(runtime, id)? {
        let guidance = match recovery {
            RunOwnershipRecovery::ForceAvailable => "stop the run first or use --force to override",
            RunOwnershipRecovery::WaitOrAskOperator => {
                "wait for the run to finish or ask the operator to stop it"
            }
        };
        return Err(OrbitError::force_overridable_run_owned(
            run_id.clone(),
            state.to_string(),
            format!(
                "status change refused: local run '{run_id}' still owns this task ({state}); {guidance}"
            ),
        ));
    }
    Ok(())
}

/// The id and state of a non-terminal local run whose submitted selection
/// names the task, if any.
pub(crate) fn live_local_run_owning(
    runtime: &Stored,
    id: &str,
) -> Result<Option<(String, JobRunState)>, OrbitError> {
    live_local_run_owning_except(runtime, id, None)
}

/// The selecting coordinator has named the task but has not admitted a leaf.
pub(crate) fn live_local_run_owning_except(
    runtime: &Stored,
    id: &str,
    selecting_run: Option<&str>,
) -> Result<Option<(String, JobRunState)>, OrbitError> {
    // Observe stored state without orphan reconciliation or step hydration.
    // Do not cap history: a newer terminal (or singular-task) run must not
    // hide an older non-terminal run whose task_ids includes this task.
    let runs = runtime
        .stores()
        .jobs()
        .list_job_runs_filtered(&JobRunQuery {
            task_id: Some(id.to_string()),
            include_steps: false,
            ..Default::default()
        })?;
    Ok(runs
        .into_iter()
        .find(|run| {
            !run.state.is_terminal()
                && Some(run.run_id.as_str()) != selecting_run
                // An act council reads the task that holds its request and
                // never works it: the operator's answer completes the task
                // while the council still sits.
                && run.job_id != orbit_types::task::ACT_COUNCIL_JOB
                && run
                    .input
                    .as_ref()
                    .is_some_and(|input| recorded_task_ids(input).contains(&id))
        })
        .map(|run| (run.run_id, run.state)))
}

/// Whether `from -> to` is a legal lifecycle edge.
///
/// The shape mirrors the diagram agents are given in the `orbit` skill:
///
/// ```text
/// proposed    → backlog | someday | in-progress | rejected
/// backlog     → proposed | someday | in-progress | rejected
/// someday     → backlog | in-progress | rejected
/// in-progress → backlog | someday | review | rejected
/// review      → backlog | in-progress | done | rejected
/// rejected    → backlog | in-progress          (reconsider)
/// blocked     → backlog | in-progress
/// *           → blocked | archived             (from any open status)
/// done and archived are terminal
/// ```
///
/// Two rules carry the governance weight. `done` is reachable only from
/// `review`, so completion always follows work that was offered for review;
/// and `done`/`archived` are terminal, so delivered or shelved work is not
/// quietly reopened — a regression gets a new task with a `regression_from`
/// relation. Reconsidering a rejection is the single exception, because a
/// rejection closes a proposal rather than recording delivery.
pub(crate) fn task_status_transition_allowed(from: TaskStatus, to: TaskStatus) -> bool {
    use TaskStatus::{
        Archived, Backlog, Blocked, Done, InProgress, Proposed, Rejected, Review, Someday,
    };

    if from == to {
        return true;
    }

    match (from, to) {
        (Done | Archived, _) => false,
        (Rejected, target) => matches!(target, Backlog | InProgress),
        // An executor must be able to block from anywhere it can still run,
        // and any open task can be shelved.
        (_, Blocked | Archived) => true,
        (Blocked, target) => matches!(target, Backlog | InProgress),
        (Proposed, target) => matches!(target, Backlog | Someday | InProgress | Rejected),
        (Backlog, target) => matches!(target, Proposed | Someday | InProgress | Rejected),
        (Someday, target) => matches!(target, Backlog | InProgress | Rejected),
        (InProgress, target) => matches!(target, Backlog | Someday | Review | Rejected),
        (Review, target) => matches!(target, Backlog | InProgress | Done | Rejected),
    }
}

/// The companion field an otherwise-legal transition still needs from its
/// caller, if the task does not already carry equivalent evidence.
///
/// This is the read-side counterpart of `ensure_status_change_allowed`. UI
/// projections use it to collect evidence before submitting a mutation while
/// the guarded update path remains the authority that accepts or refuses it.
pub(crate) fn task_status_transition_required_field(
    runtime: &Run,
    task: &Task,
    target: TaskStatus,
) -> Result<Option<&'static str>, OrbitError> {
    if !task_status_transition_allowed(task.status, target) || task.status == target {
        return Ok(None);
    }

    match target {
        TaskStatus::InProgress if in_progress_transition_requires_plan(task.status) => {
            if has_execution_plan(&task.plan) {
                Ok(None)
            } else {
                Ok(Some("plan"))
            }
        }
        TaskStatus::Done
            if !completion_evidence_present(runtime, task, &TaskUpdateParams::default())? =>
        {
            Ok(Some("execution_summary"))
        }
        _ => Ok(None),
    }
}

/// Refuse a status change the lifecycle does not allow, or one whose
/// preconditions the task does not yet meet.
///
/// `params` is the same write that carries the status, so a caller may supply
/// the missing plan or execution summary in the call that transitions — the
/// precondition is read from the task the write would produce, not from the
/// one it started with.
pub(crate) fn ensure_status_change_allowed(
    runtime: &Run,
    task: &Task,
    params: &TaskUpdateParams,
    target: TaskStatus,
) -> Result<(), OrbitError> {
    ensure_status_change_allowed_after_stopping(runtime, task, params, target, &[])
}

pub(super) fn ensure_status_change_allowed_after_stopping(
    runtime: &Run,
    task: &Task,
    params: &TaskUpdateParams,
    target: TaskStatus,
    stopping: &[String],
) -> Result<(), OrbitError> {
    let from = task.status;
    if from == target {
        return Ok(());
    }
    if !task_status_transition_allowed(from, target) {
        let reason = unreachable_reason(from, target);
        return Err(refused(&task.id, from, target, &reason));
    }

    if target == TaskStatus::Done {
        ensure_post_deploy_criteria_met(runtime.stored(), task)?;
        ensure_completion_run_stopped_except(
            runtime,
            task,
            params.job_run_id.as_ref().and_then(|id| id.as_deref()),
            None,
            stopping,
        )?;
    }

    match target {
        TaskStatus::InProgress if in_progress_transition_requires_plan(from) => {
            let plan = params.plan.as_deref().unwrap_or(task.plan.as_str());
            ensure_task_has_execution_plan(&task.id, plan)
        }
        TaskStatus::Done if !completion_evidence_present(runtime, task, params)? => Err(refused(
            &task.id,
            from,
            target,
            "completion requires a non-empty execution summary, or a job run ID whose run \
             finished successfully",
        )),
        _ => Ok(()),
    }
}

/// The statuses a claim recovery may move `task` to: every recovery status
/// the lifecycle table allows from the task's status, with `done` only when
/// it would pass the ordinary completion gates now. Advisory for a picker:
/// the guarded recovery stays the authority that accepts or refuses.
pub(crate) fn claim_recovery_targets(runtime: &Run, task: &Task) -> Vec<TaskStatus> {
    CLAIM_RECOVERY_STATUSES
        .into_iter()
        .filter(|target| task_status_transition_allowed(task.status, *target))
        .filter(|target| {
            *target != TaskStatus::Done
                || ensure_claim_recovery_target(runtime, task, *target).is_ok()
        })
        .collect()
}

/// Refuse a claim recovery target the lifecycle does not allow from the
/// task's status, naming the rule. A `done` target passes the same completion
/// gates an ordinary completion does: the table (`done` only from `review`),
/// completion evidence, owed post-deploy criteria, a stopped run and applied
/// mutation proposals. Recovery never bypasses them.
pub(crate) fn ensure_claim_recovery_target(
    runtime: &Run,
    task: &Task,
    target: TaskStatus,
) -> Result<(), OrbitError> {
    if !CLAIM_RECOVERY_STATUSES.contains(&target) {
        return Err(refused(
            &task.id,
            task.status,
            target,
            "claim recovery fences the attempt, so it cannot leave the task 'in-progress' \
             or return it to 'proposed'",
        ));
    }
    ensure_status_change_allowed(runtime, task, &TaskUpdateParams::default(), target)?;
    if target == TaskStatus::Done {
        task::ensure_mutation_proposals_applied(runtime.stored(), task)?;
    }
    Ok(())
}

/// Check the shared completion preconditions under the task write lock.
/// Run ownership remains a separate gate because each writer has its own
/// replacement and calling-run exemptions.
pub(crate) fn ensure_completion_gates(runtime: &Stored, task: &Task) -> Result<(), OrbitError> {
    ensure_post_deploy_criteria_met(runtime, task)?;
    task::ensure_mutation_proposals_applied(runtime, task)?;
    task::ensure_resolves_are_workspace_local(runtime, task)
}

/// Every ordinary completion writer checks the same persisted measurement
/// record under the task lock. A successful run or review cannot substitute
/// for an operator's post-deploy result, including on a reused candidate.
/// Only the explicitly audited human force path may bypass this precondition.
pub(crate) fn ensure_post_deploy_criteria_met(
    runtime: &Stored,
    task: &Task,
) -> Result<(), OrbitError> {
    let owed = task::outstanding_owed_criteria(runtime, &task.id, None)?;
    if owed.is_empty() {
        return Ok(());
    }
    Err(OrbitError::PolicyDenied(format!(
        "completion requires an operator's post-deploy met record for criteria {}; \
         owed or failed measurements cannot complete",
        owed.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    )))
}

/// Refuse completion while a linked implementation run (or a recorded child)
/// still has its original owner. The trusted delivery activity exempts only
/// its own run: that run necessarily remains Running until its last step exits.
/// A simultaneous replacement of `job_run_id` cannot hide the original link.
pub(crate) fn ensure_completion_run_stopped(
    runtime: &Run,
    task: &Task,
    replacement_run_id: Option<&str>,
    calling_run_id: Option<&str>,
) -> Result<(), OrbitError> {
    ensure_completion_run_stopped_except(runtime, task, replacement_run_id, calling_run_id, &[])
}

pub(super) fn ensure_completion_run_stopped_except(
    runtime: &Run,
    task: &Task,
    replacement_run_id: Option<&str>,
    calling_run_id: Option<&str>,
    stopping: &[String],
) -> Result<(), OrbitError> {
    let mut pending = Vec::new();
    if runtime.stored().task_run_is_local(task) {
        pending.extend(task.job_run_id.clone());
    }
    pending.extend(
        replacement_run_id
            .filter(|id| {
                runtime.stored().task_run_is_local(task) || task.job_run_id.as_deref() != Some(*id)
            })
            .map(str::to_string),
    );
    let mut visited = HashSet::new();

    while let Some(run_id) = pending.pop() {
        let run_id = run_id.trim();
        if run_id.is_empty() || !visited.insert(run_id.to_string()) {
            continue;
        }
        let Some(run) = TaskJob(runtime).stored_job_run(run_id)? else {
            continue;
        };
        if Some(run_id) != calling_run_id
            && !stopping.iter().any(|id| id == run_id)
            && TaskJob(runtime).run_owner_verified(&run)
        {
            return Err(OrbitError::TaskCompletionLiveRun {
                task_id: task.id.clone(),
                run_id: run_id.to_string(),
            });
        }
        if let Some(state) = TaskJob(runtime).stored_run_state(run_id)? {
            pending.extend(
                state
                    .child_dispatches
                    .into_iter()
                    .map(|child| child.child_run_id),
            );
        }
    }
    Ok(())
}

/// The precondition a refused edge is missing, in the terms of the pair that
/// was asked for rather than of the table that refused it.
fn unreachable_reason(from: TaskStatus, to: TaskStatus) -> String {
    match (from, to) {
        (_, TaskStatus::Done) => "'done' is reachable only from 'review'".to_string(),
        (TaskStatus::Done | TaskStatus::Archived, _) => {
            "delivered and archived work does not reopen; file a new task with a \
             'regression_from' relation instead"
                .to_string()
        }
        (TaskStatus::Rejected, _) => {
            "a rejection is only reconsidered back to 'backlog' or 'in-progress'".to_string()
        }
        _ => {
            let reachable_statuses = TaskStatus::ALL
                .into_iter()
                .filter(|status| *status != from && task_status_transition_allowed(from, *status))
                .map(|status| format!("'{status}'"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("you can move it to: {reachable_statuses}")
        }
    }
}

fn refused(id: &str, from: TaskStatus, to: TaskStatus, reason: &str) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "task '{id}' cannot move from '{from}' to '{to}': {reason}"
    ))
}

/// Whether the task carries evidence that the work it claims to complete was
/// actually performed: an execution summary someone wrote, or a job run that
/// finished successfully.
fn completion_evidence_present(
    runtime: &Run,
    task: &Task,
    params: &TaskUpdateParams,
) -> Result<bool, OrbitError> {
    let summary = params
        .execution_summary
        .as_deref()
        .unwrap_or(task.execution_summary.as_str());
    if !summary.trim().is_empty() {
        return Ok(true);
    }

    let job_run_id = match &params.job_run_id {
        Some(replacement) => replacement.as_deref().filter(|id| {
            runtime.stored().task_run_is_local(task) || task.job_run_id.as_deref() != Some(*id)
        }),
        None => task
            .job_run_id
            .as_deref()
            .filter(|_| runtime.stored().task_run_is_local(task)),
    };
    let Some(job_run_id) = job_run_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(false);
    };

    Ok(TaskJob(runtime)
        .stored_job_run(job_run_id)?
        .is_some_and(|run| run.state == JobRunState::Success))
}

/// Whether `plan` is an execution plan: not blank and not the unauthored
/// placeholder. The one predicate the in-progress lifecycle gate, the source
/// repair admission and the landing stop's options all read.
pub(crate) fn has_execution_plan(plan: &str) -> bool {
    let normalized = plan.trim();
    !(normalized.is_empty() || normalized == UNAUTHORED_TASK_PLAN_PLACEHOLDER)
}

pub(crate) fn ensure_task_has_execution_plan(id: &str, plan: &str) -> Result<(), OrbitError> {
    if !has_execution_plan(plan) {
        return Err(OrbitError::InvalidInput(format!(
            "task '{id}' requires a non-empty execution plan before transitioning to in-progress; \
             set `plan` with `orbit.task.update` ({{\"id\":\"{id}\",\"plan\":\"<plan>\"}})"
        )));
    }
    Ok(())
}

/// `backlog` and `in-progress` are the statuses a managed run picks work up
/// from, where the plan is authored by the executing agent at start time.
/// Every other source is a human or agent starting work directly, which must
/// bring a plan with it.
pub(crate) fn in_progress_transition_requires_plan(from_status: TaskStatus) -> bool {
    !matches!(from_status, TaskStatus::Backlog | TaskStatus::InProgress)
}

/// Whether a `blocked → in-progress` write closes out a rescued task rather
/// than starting work on it [ORB-14931].
///
/// When a blocked task's work lands outside its run (a PR merged by hand),
/// the operator walks it `blocked → in-progress → review → done`. That first
/// step starts no run, so the footprint guard on starting work must not refuse
/// it because another run holds a claim on the same files. The write says it is
/// a close by carrying the `execution_summary` the close needs, and only an
/// operator caller with no agent identity can make it: an agent or drain moving
/// the same task still starts work and is refused on an overlapping claim.
pub(crate) fn is_operator_rescue_close(
    from: TaskStatus,
    to: TaskStatus,
    execution_summary: Option<&str>,
    operator: bool,
) -> bool {
    operator
        && from == TaskStatus::Blocked
        && to == TaskStatus::InProgress
        && execution_summary.is_some_and(|summary| !summary.trim().is_empty())
}
