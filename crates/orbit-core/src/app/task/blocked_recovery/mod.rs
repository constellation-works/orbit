//! The blocked-task recovery backstop.
//!
//! Some failures block a task where no pipeline hook sees them: run
//! finalization (`workflow_run_failed`, `workflow_run_interrupted`), a failed
//! claim settlement (`claim_failed`), and a gate or auto run that fails before
//! its leaf starts (a `workflow_run_failed` naming `task_gate_pipeline` or
//! `task_auto_pipeline`). On the owner, each clock tick finds those blocks and
//! dispatches `blocked_task_recovery_pipeline` for each, which runs the
//! `final_recovery` activity and applies its decision through
//! [`crate::app::task::apply_final_recovery`] — the same applier, crew pool and
//! requeue bound as every other final-recovery caller.
//!
//! A *block episode* is the history entry that moved the task to `blocked`.
//! Each episode gets at most one recovery, and none when:
//!
//! - a final-recovery decision was already recorded on or after the block;
//! - someone other than Orbit's own automation commented on the task,
//!   changed its fields or status, or attached an artifact after the block —
//!   a human's attributed call stands;
//! - the task was written after the block by a change no actor is recorded
//!   for — a legacy field-only write may leave no history, so the backstop
//!   cannot prove it was not a human's and leaves the task alone;
//! - a recovery run for the episode already exists (the episode key is also
//!   the run's admission key, so two ticks cannot admit two runs);
//! - the block is older than [`MAX_EPISODE_AGE_HOURS`];
//! - the blocking note carries the validation-environment marker: required
//!   validation lacked a tool, which no task decision fixes [ORB-13987].
//!
//! The backstop never resumes: `resume` is escalated, and `requeue` is how
//! work restarts. Its agent is told so: the recovery input lists only the
//! decisions this lane applies ([`BACKSTOP_DECISIONS`]) and states that its
//! checkout is discarded. The input and every escalation name the failed run's
//! retained candidate — its worktree and changed paths, read without touching
//! them — which is where any unfinished work still is. A recovery run that ends
//! without applying a decision — the agent crashed, timed out or the worker
//! died — is settled on a later tick as an escalation, so every dispatched
//! episode ends with one recorded decision.
//!
//! Enabled when `workflow.purpose_crews.final_recovery` is non-empty and this runtime
//! owns the workspace's task records; `workflow.purpose_crews.final_recovery = []` turns it off.

mod backstop;
mod episode;
mod input;
mod next_step;
mod next_step_run;
mod readout;
mod recheck;
pub(crate) mod steps;
mod triage;

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskHistoryEntry};
use std::path::{Path, PathBuf};

#[cfg(all(test, not(feature = "test-support")))]
pub(crate) use backstop::blocked_recovery_view;
pub(crate) use backstop::blocked_recovery_views;
pub use backstop::run_blocked_task_recovery_tick;
pub(crate) use backstop::{
    blocked_task_recovery_disabled_reason, create_recovery_checkout, remove_recovery_checkout,
};
pub(crate) use episode::BlockSource;
pub(in crate::app::task) use episode::read_run_failure_block;
pub use episode::{EpisodeDisposition, FinalRecoveryRecord};
pub use input::BlockedRecoveryInput;
pub(crate) use input::BlockedRecoveryPreparation;
pub use next_step::blocked_next_step;
pub(crate) use next_step_run::{
    NextStepPress, next_step_card, next_step_name, next_step_tool, run_next_step,
    why_stuck_next_steps,
};
pub(crate) use readout::block_json;
pub(crate) use recheck::BlockedRecheckSettlement;
pub(crate) use triage::blocked_triage_view;
pub(crate) use triage::{
    BLOCKED_TASK_TRIAGE_RESUMED_EVENT, BLOCKED_TASK_TRIAGED_EVENT, TriageCandidacy,
    triage_candidacy,
};
pub(crate) use triage::{
    LegacyBlockedTriageDisposition, LegacyBlockedTriageOutcome, LegacyBlockedTriageRecord,
    decode_blocked_task_triaged, is_legacy_triage_requeue_binding,
};

#[cfg(feature = "test-support")]
pub use backstop::blocked_recovery_view;
#[cfg(feature = "test-support")]
pub use recheck::{RecheckKind, recheck_blocked_tasks};

/// The job the backstop dispatches, one run per block episode.
pub const BLOCKED_TASK_RECOVERY_JOB: &str = "blocked_task_recovery_pipeline";

/// Recovery runs live at once; further episodes wait for a later tick.
pub(crate) const MAX_ACTIVE_BLOCKED_RECOVERIES: usize = 2;

/// Blocks older than this are left to a human. It also bounds the first tick
/// after an upgrade, which would otherwise recover every historical block.
pub(crate) const MAX_EPISODE_AGE_HOURS: i64 = 72;

/// How far a task's `updated_at` may trail its newest attributed write and
/// still be that write: an appended comment or history entry is stamped just
/// before the record is rewritten.
pub(crate) const ATTRIBUTION_SLACK_MS: i64 = 500;

/// Run-input field holding the episode key; the keyed admission matches it.
const EPISODE_KEY_FIELD: &str = "episode_key";

/// Newest recovery runs the keyed admission and the tick look through.
const RUN_SCAN_LIMIT: usize = 500;

const TRIGGER_NAME: &str = "blocked-task-recovery";

const TRIGGER_CONSUMER: &str = "clock-sweep";

/// The `final_recovery` decisions the backstop applies. `resume` is absent: a
/// blocked task has no live run to resume in place, so `resume_run` starts a
/// resumed run instead.
pub(crate) const BACKSTOP_DECISIONS: [&str; 9] = [
    "complete_no_diff",
    "reject",
    "archive",
    "requeue",
    "escalate",
    "decide",
    "resume_run",
    "rerun_ci",
    "friction_reported",
];

/// What the backstop's lane cannot do, stated in its agent's input.
pub(crate) const BACKSTOP_LANE_CONTRACT: &str = "Blocked-task backstop: the failed run is over and \
    nothing resumes it. Your checkout is a fresh detached checkout of base_sha that is removed \
    after your decision; nothing you change in it is committed or delivered, so do not implement \
    or validate the task there. `resume` is not available and is applied as `escalate`. When the \
    task's work should continue, escalate naming `retained_candidate`, or requeue for a fresh \
    attempt. `resume_run` and `rerun_ci` are the mechanical steps to try before a human decides. `retained_candidate` is evidence only: never modify it.";

/// The run that blocked `task`: the one its current block episode names, else
/// the one it last ran.
pub(in crate::app::task) fn blocking_run_of(
    task: &Task,
    history: &[TaskHistoryEntry],
) -> Option<String> {
    readout::current_block(history)
        .and_then(readout::blocking_run_id)
        .map(str::to_string)
        .or_else(|| task.job_run_id.clone())
}

/// The checkout a recovery run's agent inspects: a detached linked worktree of
/// the base, private to the run and removed when its decision is applied.
pub(crate) fn recovery_checkout_path(
    state_dir: &Path,
    run_id: &str,
) -> Result<PathBuf, OrbitError> {
    if run_id.is_empty()
        || !run_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(OrbitError::InvalidInput(format!(
            "recovery run id '{run_id}' cannot name a checkout"
        )));
    }
    Ok(recovery_checkouts_dir(state_dir).join(run_id))
}

/// Where every recovery run's checkout lives.
pub(super) fn recovery_checkouts_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("recovery-checkouts")
}

#[cfg(test)]
mod tests;
