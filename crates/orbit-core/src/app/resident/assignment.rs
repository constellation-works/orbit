//! Who owns the assignment's status across a mandate's life: core, never the
//! cycle's agent (its own run holds the task, and the lifecycle refuses a
//! run-owned status change).
//!
//! - **Active.** A valid mandate puts its assignment in `in-progress`: when the
//!   dashboard creates it, when a screened task write attaches it, and at
//!   the latest when a cycle starts. `backlog` would offer it to drains, and
//!   `proposed` to task-pilot; neither says what the mandate is doing.
//! - **Handed off.** A `handoff` checkpoint is the agent's durable request.
//!   `resident_finalize` settles it by moving the assignment to `review`, which
//!   ends the cycles; `resident_observe` settles one whose finalize never ran.
//!   A routine deadline handoff from a seat closes the assignment as archived.
//! - **Stopped.** `orbit.resident.control stop` moves it to `review` once no
//!   cycle is live ([`super::control::hand_off_stopped_resident`]).
//!
//! `review` is reachable only from `in-progress`, so settling walks an
//! assignment that is still elsewhere through it.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskComment, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::ResidentCheckpoint;

use super::{ResidentMandateState, due, resident_mandate_ended};
use crate::app::task;
use crate::app::task::task_status_transition_required_field;
use crate::app::task::{DisabledCycleRoutine, ResidentMandateAttachment, TaskUpdateParams};
use crate::runtime::Run;

/// The outcome a checkpoint names to hand the mandate to its human.
const RESIDENT_HANDOFF_OUTCOME: &str = "handoff";

/// The plan a system-activated assignment gets when it has none: `in-progress`
/// requires one.
const RESIDENT_ASSIGNMENT_PLAN: &str = "Run bounded resident cycles against this mandate \
     until its exit criteria hold, its deadline passes or an operator stops it.";

/// Where a test learns that a settlement reached the write that takes seat
/// admission, so it can scan the assignment's bundle at that exact point.
#[cfg(feature = "test-support")]
static ACTIVATION_SIGNAL: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>> =
    std::sync::Mutex::new(None);

/// Where the assignment goes after its mandate ends.
pub(super) enum AssignmentHandoff {
    Review,
    Archive,
}

/// Outcome of settling a resident handoff or past-deadline seated shift.
pub(super) struct SettledResidentHandoff {
    /// Settlement result (`archived`, `review`, `already`, `cycle_live` or `refused: ...`).
    pub(super) outcome: String,
    /// Whether settlement already closed and cleared any dead live cycle (or
    /// observed a still-live/ended mandate), so callers must not clear it again.
    pub(super) live_cycle_settled: bool,
}

/// Apply the effects of a stored mandate and report its workspace's
/// cycle-routine status. Attachment remains successful when activation
/// cannot run or the routine is disabled.
pub(super) fn finish_resident_mandate_attachment(
    rt: &Run,
    task_id: &str,
) -> (Option<Task>, ResidentMandateAttachment) {
    let activated = activate_resident_assignment(rt, task_id);
    let disabled_routine = super::read::resident_cycle_routine_disabled(rt).map(|name| {
        let reason = super::resident_cycle_routine_disabled_reason(&name);
        DisabledCycleRoutine { name, reason }
    });
    (activated, ResidentMandateAttachment { disabled_routine })
}

/// Move a `proposed` or `backlog` assignment of an active mandate to
/// `in-progress`, returning the moved task. Anything else changes nothing.
/// Never fails its caller: the mandate still works from its old status and
/// the next cycle retries, so a refusal is only logged.
pub(super) fn activate_resident_assignment(rt: &Run, task_id: &str) -> Option<Task> {
    let activate = || -> Result<Option<Task>, OrbitError> {
        let task = task::get_task(rt.stored(), task_id)?;
        if !matches!(task.status, TaskStatus::Proposed | TaskStatus::Backlog) {
            return Ok(None);
        }
        let history = task::get_task_history(rt.stored(), task_id)?;
        let view = super::read::resident_view(rt, task.clone(), &history)?;
        if view.state().0 != ResidentMandateState::Active {
            return Ok(None);
        }
        resident_assignment_to_in_progress(rt, &task).map(Some)
    };
    activate().unwrap_or_else(|error| {
        tracing::warn!(task_id, "resident assignment not activated: {error}");
        None
    })
}

/// Run `operation` with `signal` notified each time a resident assignment's
/// walk to `in-progress` is about to write, before it waits on seat admission.
///
/// The signal is cleared when `operation` returns, including on panic.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn with_resident_activation_signal_for_test<T>(
    signal: std::sync::mpsc::Sender<()>,
    operation: impl FnOnce() -> T,
) -> T {
    fn set(value: Option<std::sync::mpsc::Sender<()>>) {
        if let Ok(mut slot) = ACTIVATION_SIGNAL.lock() {
            *slot = value;
        }
    }
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            set(None);
        }
    }
    set(Some(signal));
    let _clear = Clear;
    operation()
}

fn resident_assignment_to_in_progress(rt: &Run, task: &Task) -> Result<Task, OrbitError> {
    #[cfg(feature = "test-support")]
    if let Ok(slot) = ACTIVATION_SIGNAL.lock()
        && let Some(signal) = slot.as_ref()
    {
        let _ = signal.send(());
    }
    let needs_plan =
        task_status_transition_required_field(rt, task, TaskStatus::InProgress)? == Some("plan");
    task::update_task_as_system(
        rt,
        &task.id,
        TaskUpdateParams {
            plan: needs_plan.then(|| RESIDENT_ASSIGNMENT_PLAN.to_string()),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
        None,
    )
}

/// Apply the settlement. A concurrent review or close wins, and retries leave
/// the existing settlement alone.
///
/// The walk to `in-progress` runs before the assignment's lock: that write
/// takes seat admission, which the keeper holds while it reads this bundle,
/// so taking it under the bundle lock would invert the order. The final
/// `review` or `archived` write needs no admission and runs under the lock.
pub(super) fn settle_resident_assignment(
    rt: &Run,
    task_id: &str,
    handoff: AssignmentHandoff,
    summary: Option<String>,
) -> Result<String, OrbitError> {
    if matches!(handoff, AssignmentHandoff::Review) {
        let task = task::get_task(rt.stored(), task_id)?;
        if task.status != TaskStatus::InProgress
            && task.status != TaskStatus::Review
            && !resident_mandate_ended(task.status)
            && let Err(error) = resident_assignment_to_in_progress(rt, &task)
        {
            return Ok(format!("refused: {error}"));
        }
    }
    task::with_task_write_locked(rt.stored(), task_id, || {
        let task = task::get_task(rt.stored(), task_id)?;
        if task.status == TaskStatus::Review || resident_mandate_ended(task.status) {
            super::ConsensusLeader(rt).release(task_id)?;
            return Ok("already".into());
        }
        let (status, summary) = match handoff {
            AssignmentHandoff::Archive => (
                TaskStatus::Archived,
                summary.filter(|_| task.execution_summary.trim().is_empty()),
            ),
            AssignmentHandoff::Review => (TaskStatus::Review, summary),
        };
        // The cycle's own run may still own the assignment during finalize.
        let moved = task::update_task_as_system(
            rt,
            task_id,
            TaskUpdateParams {
                execution_summary: summary,
                status: Some(status),
                ..Default::default()
            },
            None,
        );
        Ok(match moved {
            Ok(_) => {
                super::ConsensusLeader(rt).release(task_id)?;
                status.cli_name().into()
            }
            Err(error) => format!("refused: {error}"),
        })
    })
}

/// Settle a `handoff` checkpoint that has not reached `review`, keeping an
/// execution summary the agent wrote and otherwise summarizing from the
/// checkpoint. Returns what happened, or `None` when none is unsettled.
pub(super) fn settle_resident_handoff(
    rt: &Run,
    task_id: &str,
    now: DateTime<Utc>,
) -> Result<Option<SettledResidentHandoff>, OrbitError> {
    let history = task::get_task_history(rt.stored(), task_id)?;
    let deadline_stop = super::control::resident_control_from_history(&history)
        .ok()
        .and_then(|control| control.last)
        .is_some_and(|(entry, _)| super::seat::is_deadline_stop(&entry));
    // A cycle can reach the deadline before the owner sweep records expiry.
    // Use the same stop and settlement path in that case.
    if super::resident_mandate_from_artifact(rt, task_id)?.is_ok_and(|mandate| {
        mandate.seat.is_some()
            && (deadline_stop || mandate.deadline.is_some_and(|deadline| deadline <= now))
    }) {
        if !deadline_stop {
            super::control::record_resident_deadline_stop(rt, task_id, now)?;
        }
        let result = super::control::hand_off_stopped_resident_at(rt, task_id, now)?;
        if result != "not_stopped" {
            return Ok(Some(SettledResidentHandoff {
                outcome: result,
                live_cycle_settled: true,
            }));
        }
    }
    let comments = task::get_task_comments(rt.stored(), task_id)?;
    let Some(checkpoint) = unsettled_resident_handoff(task_id, &comments, &history) else {
        return Ok(None);
    };
    let task = task::get_task(rt.stored(), task_id)?;
    let summary = task.execution_summary.trim().is_empty().then(|| {
        format!(
            "Resident handed off in cycle {}.\n\n{}",
            checkpoint.cycle, checkpoint.notes
        )
    });
    settle_resident_assignment(rt, task_id, AssignmentHandoff::Review, summary).map(|outcome| {
        Some(SettledResidentHandoff {
            outcome,
            live_cycle_settled: false,
        })
    })
}

/// The latest checkpoint if it asked for a handoff that has not reached
/// `review`. A move to `review` after it settled it, so an operator who reopens
/// a handed-off assignment resumes its cycles instead of being handed off again.
fn unsettled_resident_handoff(
    task_id: &str,
    comments: &[TaskComment],
    history: &[TaskHistoryEntry],
) -> Option<ResidentCheckpoint> {
    let (at, checkpoint) = due::latest_checkpoint_with_time(task_id, comments)?;
    let settled = history
        .iter()
        .any(|entry| entry.to_status == Some(TaskStatus::Review) && entry.at >= at);
    (checkpoint.outcome == RESIDENT_HANDOFF_OUTCOME && !settled).then_some(checkpoint)
}
