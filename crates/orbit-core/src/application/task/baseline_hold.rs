//! Whether a backlog task is still held for a red base [ORB-14258].
//!
//! A delivery whose required command fails on its base exactly as on the
//! candidate moves the task to `backlog` under a `baseline_red_hold` history
//! entry — written by the failure handoff, by run finalization, or by the
//! owner when a follower releases its claim for that reason. Both admission
//! paths ask [`OrbitRuntime::standing_baseline_hold`] before handing the task
//! out: the local drain's backlog snapshot and the owner's pull admission.
//!
//! The hold is the task's latest status decision. Any later status change —
//! an operator moving the task, another run admitting it — supersedes it.
//!
//! Whether it still stands is the engine's
//! [`baseline_hold_status`](orbit_engine::baseline_hold_status), which may run
//! the whole required command on a new base tip. That never happens on a read
//! or admission path [ORB-14739], nor inside the clock tick, which holds the
//! host's sweep lock [ORB-14823]. The tick
//! ([`OrbitRuntime::run_baseline_hold_tick`]) judges each standing hold only
//! from recorded base results. When a hold's base moved to a tip nobody has
//! checked, it dispatches one detached [`BASELINE_HOLD_REFRESH_JOB`] run per
//! workspace at a time, whose step ([`OrbitRuntime::refresh_baseline_holds`])
//! runs the command. An inconclusive attempt suppresses further refreshes
//! for that tip and command for 15 minutes, or until the base moves.
//! Either records the verdict as a
//! `baseline_red_hold_verdict` history entry, which changes no status.
//! Admission reads only the latest verdict after the hold. A hold with no
//! verdict yet stays held until one is recorded.
//!
//! [ORB-15374] The tick also makes sure every standing hold that its check
//! does not lift has its red base failure's one open repair task
//! ([`super::baseline_repair`]), and the
//! readiness detail and each verdict name the failures the hold recorded.

use std::time::Instant;

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_engine::{
    BaselineHoldStatus, DispatchError, baseline_hold_status, recorded_baseline_hold_status,
};
use orbit_store::contract::JobRunQuery;
use orbit_types::task::{Task, TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    BASELINE_RED_HOLD_VERDICT_EVENT, BaselineHoldVerdict, BaselineRedHold, JobRunState,
    JobRunTrigger,
};
use serde_json::{Value, json};

use super::baseline_repair::{RepairIndex, RepairLink};
use super::{SYSTEM_ACTOR_LABEL, TaskRecordUpdateParams};
use crate::OrbitRuntime;
use crate::application::contracts::EngineHostPort;
use crate::application::task::{TaskJobPort, TaskRecords};

/// The job a clock tick dispatches to check holds whose base moved to a tip
/// with no recorded result; at most one run per workspace is live.
pub const BASELINE_HOLD_REFRESH_JOB: &str = "baseline_hold_refresh_pipeline";
/// Trigger recorded on each refresh run the tick submits.
const TRIGGER_NAME: &str = "baseline-hold-refresh";
const TRIGGER_CONSUMER: &str = "clock-sweep";
/// Recent refresh runs scanned for a live one.
const RUN_SCAN_LIMIT: usize = 20;

// One task id whose history read the next baseline-hold pass treats as
// unreadable. A corrupt bundle fails the backlog listing itself, so the
// per-task isolation this pass owes cannot be reached by damaging a document.
#[cfg(test)]
thread_local! {
    pub(super) static FAIL_BASELINE_HOLD_HISTORY: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// What one check of the standing baseline-red holds did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BaselineHoldRefresh {
    /// Tasks whose hold the check lifted.
    pub lifted: Vec<String>,
    /// Tasks still held, with a newly recorded verdict.
    pub held: Vec<String>,
    /// Tasks whose base moved to a tip with no recorded result, left to a
    /// refresh run. Only the clock tick leaves any.
    pub unchecked: Vec<String>,
    /// The refresh run the clock tick started for `unchecked`, if any.
    pub dispatched: Option<String>,
    /// Repair tasks the clock tick filed for a red base failure no open
    /// repair task tracked [ORB-15374].
    pub repairs_filed: Vec<String>,
    /// Held tasks the clock tick linked to an open repair task.
    pub repairs_linked: Vec<String>,
    /// Why the check did nothing, when it stood down.
    pub skipped: Option<String>,
}

impl OrbitRuntime {
    /// Why `task` is withheld from admission for a red base, or `None` when
    /// no hold stands. Reads only the task's history: the verdict is the
    /// clock tick's or its refresh run's, never computed here.
    pub(crate) fn standing_baseline_hold(&self, task: &Task) -> Result<Option<String>, OrbitError> {
        if task.status != TaskStatus::Backlog {
            return Ok(None);
        }
        let history = self.get_task_history(&task.id)?;
        Ok(standing_baseline_hold_from_history(task, &history))
    }

    /// One clock tick's check of the standing baseline-red holds
    /// [ORB-14823]. It judges each hold only from recorded base results and
    /// never runs a required command, so it stays short while the tick holds
    /// the host's sweep lock. When some hold's base moved to a tip with no
    /// recorded result, it dispatches one [`BASELINE_HOLD_REFRESH_JOB`] run to
    /// check it, unless one is already live. No new hold is read after
    /// `deadline`; the next tick resumes.
    pub fn run_baseline_hold_tick(
        &self,
        deadline: Instant,
    ) -> Result<BaselineHoldRefresh, OrbitError> {
        let repo = &self.paths().repo_root;
        let mut refresh = self.check_baseline_holds(
            Some(deadline),
            &|hold| recorded_baseline_hold_status(&self.engine_host(), repo, hold),
            Some(&mut RepairIndex::default()),
        )?;
        if refresh.unchecked.is_empty() || self.baseline_hold_refresh_live()? {
            return Ok(refresh);
        }
        let run_id = crate::app::port::TaskJob(self).submit_routine_run(
            BASELINE_HOLD_REFRESH_JOB,
            json!({}),
            SYSTEM_ACTOR_LABEL,
            None,
            JobRunTrigger::state_routine(TRIGGER_NAME, TRIGGER_CONSUMER),
        )?;
        refresh.dispatched = Some(run_id);
        Ok(refresh)
    }

    /// Re-evaluate every backlog task's standing baseline-red hold and record
    /// each changed verdict: the step of a [`BASELINE_HOLD_REFRESH_JOB`] run.
    ///
    /// The check may run the hold's required command on a new base tip (once
    /// per tip and command for a conclusive result; inconclusive attempts
    /// retry after a 15-minute back-off), so it runs only in
    /// that detached run, never on a read or admission path or inside the
    /// clock tick. Holds sharing a base and command share that run. No new
    /// hold is started after `deadline`.
    pub fn refresh_baseline_holds(
        &self,
        deadline: Option<Instant>,
    ) -> Result<BaselineHoldRefresh, OrbitError> {
        let repo = &self.paths().repo_root;
        self.check_baseline_holds(
            deadline,
            &|hold| Some(baseline_hold_status(&self.engine_host(), repo, hold)),
            None,
        )
    }

    /// Judge every standing, unlifted hold with `status` and record each
    /// changed verdict. A hold `status` cannot judge is listed `unchecked`.
    /// With `repairs`, which only the clock tick passes, each hold that
    /// `status` does not lift is linked to its red base failure's repair
    /// task, filed when none is open ([`super::baseline_repair`]).
    fn check_baseline_holds(
        &self,
        deadline: Option<Instant>,
        status: &dyn Fn(&BaselineRedHold) -> Option<BaselineHoldStatus>,
        mut repairs: Option<&mut RepairIndex>,
    ) -> Result<BaselineHoldRefresh, OrbitError> {
        let mut refresh = BaselineHoldRefresh::default();
        if self.role().is_worker() {
            refresh.skipped =
                Some("a claimed worker never checks baseline holds; its owner does".to_string());
            return Ok(refresh);
        }
        if let Some(owner) = self.role().replica_owner() {
            refresh.skipped = Some(format!(
                "this replica checkout does not own its task records; machine '{owner}' checks \
                 their baseline holds"
            ));
            return Ok(refresh);
        }
        for task in
            self.list_tasks_filtered(Some(TaskStatus::Backlog), None, None, None, None, None)?
        {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                break;
            }
            let history = match self.baseline_hold_task_history(&task.id) {
                Ok(history) => history,
                Err(error) => {
                    tracing::warn!(
                        task_id = %task.id,
                        "could not read a baseline-held task's history: {error}"
                    );
                    continue;
                }
            };
            let Some(standing) = StandingHold::latest(&history) else {
                continue;
            };
            if standing
                .verdict
                .as_ref()
                .is_some_and(|verdict| verdict.lifted)
            {
                continue;
            }
            // Judge first: a hold the base already lifts has no failure left
            // to repair, so filing one for it would only leave backlog noise.
            let judged = status(&standing.hold);
            if !matches!(judged, Some(BaselineHoldStatus::Lifted(_)))
                && let Some(index) = repairs.as_deref_mut()
            {
                match self.link_baseline_red_repair(&task, &standing.hold, index) {
                    Ok(RepairLink::Filed(repair_id)) => refresh.repairs_filed.push(repair_id),
                    Ok(RepairLink::Linked(_)) => refresh.repairs_linked.push(task.id.clone()),
                    Ok(RepairLink::Unchanged) => {}
                    Err(error) => tracing::warn!(
                        task_id = %task.id,
                        "could not file or link a red base repair task: {error}"
                    ),
                }
            }
            let verdict = match judged {
                None => {
                    refresh.unchecked.push(task.id.clone());
                    continue;
                }
                Some(BaselineHoldStatus::Holding(reason)) => BaselineHoldVerdict {
                    lifted: false,
                    reason,
                },
                Some(BaselineHoldStatus::Lifted(reason)) => BaselineHoldVerdict {
                    lifted: true,
                    reason,
                },
            };
            if standing.verdict.as_ref() == Some(&verdict) {
                continue;
            }
            match self.record_baseline_hold_verdict(&task.id, &standing.hold, &verdict) {
                Ok(false) => {}
                Ok(true) if verdict.lifted => {
                    tracing::info!(task_id = %task.id, why = verdict.reason, "baseline red hold lifted");
                    refresh.lifted.push(task.id.clone());
                }
                Ok(true) => refresh.held.push(task.id.clone()),
                Err(error) => tracing::warn!(
                    task_id = %task.id,
                    "could not record a baseline red hold verdict: {error}"
                ),
            }
        }
        Ok(refresh)
    }

    /// History of one backlog task. A failure here is one task's document,
    /// not a reason to abandon every later hold in the workspace.
    fn baseline_hold_task_history(
        &self,
        task_id: &str,
    ) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
        #[cfg(test)]
        if FAIL_BASELINE_HOLD_HISTORY.with(|fail| fail.borrow().as_deref() == Some(task_id)) {
            return Err(OrbitError::Store(format!(
                "task {task_id} history is unreadable"
            )));
        }
        self.get_task_history(task_id)
    }

    /// Whether a [`BASELINE_HOLD_REFRESH_JOB`] run is still live here.
    fn baseline_hold_refresh_live(&self) -> Result<bool, OrbitError> {
        Ok(self
            .stores()
            .jobs()
            .list_job_runs_filtered(&JobRunQuery {
                job_id: Some(BASELINE_HOLD_REFRESH_JOB.to_string()),
                limit: Some(RUN_SCAN_LIMIT),
                include_steps: false,
                ..JobRunQuery::default()
            })?
            .iter()
            .any(|run| !run.state.is_terminal() && run.state != JobRunState::Skipped))
    }

    /// Append `verdict` to `task_id`'s history if `hold` is still its standing
    /// hold. `false` when a later status decision superseded it, or when the
    /// latest verdict already says the same: the tick and a refresh run may
    /// judge one hold at once.
    fn record_baseline_hold_verdict(
        &self,
        task_id: &str,
        hold: &BaselineRedHold,
        verdict: &BaselineHoldVerdict,
    ) -> Result<bool, OrbitError> {
        let note = verdict.text();
        let mut recorded = false;
        self.stores()
            .tasks()
            .with_task_write_lock(task_id, &mut || {
                let current = StandingHold::latest(&self.get_task_history(task_id)?);
                if current.is_none_or(|current| {
                    current.hold != *hold || current.verdict.as_ref() == Some(verdict)
                }) {
                    return Ok(());
                }
                let expected_status = Some(vec![TaskStatus::Backlog]);
                self.stores().task_records().update(
                    task_id,
                    TaskRecordUpdateParams {
                        actor: "system".into(),
                        append_history: vec![TaskHistoryEntry {
                            at: Utc::now(),
                            by: "system".into(),
                            event: BASELINE_RED_HOLD_VERDICT_EVENT.into(),
                            note: Some(note.clone()),
                            from_status: None,
                            to_status: None,
                            operation_id: None,
                            decision: Some(TaskDecision::BaselineHoldVerdict(verdict.clone())),
                            surface: None,
                            caller: None,
                        }],
                        expected_status,
                        ..Default::default()
                    },
                )?;
                recorded = true;
                Ok(())
            })?;
        Ok(recorded)
    }
}

/// The hold the task's latest status decision put it under, with the latest
/// verdict recorded since.
struct StandingHold {
    hold: BaselineRedHold,
    verdict: Option<BaselineHoldVerdict>,
}

impl StandingHold {
    fn latest(history: &[TaskHistoryEntry]) -> Option<Self> {
        let at = history
            .iter()
            .rposition(|entry| entry.to_status.is_some())?;
        let entry = &history[at];
        if entry.to_status != Some(TaskStatus::Backlog) {
            return None;
        }
        let hold = BaselineRedHold::from_entry(entry)?;
        let verdict = history[at + 1..]
            .iter()
            .rev()
            .find_map(BaselineHoldVerdict::from_entry);
        Some(Self { hold, verdict })
    }
}

/// Why `task` is withheld for a red base, from history the caller already
/// read. A task that is not `backlog` has none. The verdict is the clock
/// tick's or its refresh run's, never computed here.
pub(crate) fn standing_baseline_hold_from_history(
    task: &Task,
    history: &[TaskHistoryEntry],
) -> Option<String> {
    if task.status != TaskStatus::Backlog {
        return None;
    }
    let standing = StandingHold::latest(history)?;
    match standing.verdict {
        Some(verdict) if verdict.lifted => None,
        Some(verdict) => Some(verdict.reason),
        None => Some(format!(
            "required validation `{}` fails on `{}` at {}{}; the hold stands until the \
             owner's clock checks a new base tip and the command passes there",
            standing.hold.command,
            if standing.hold.base_ref.is_empty() {
                "the base"
            } else {
                standing.hold.base_ref.as_str()
            },
            standing.hold.base_sha,
            standing.hold.failures_clause()
        )),
    }
}

/// `refresh_baseline_holds`: the only step of [`BASELINE_HOLD_REFRESH_JOB`].
/// Re-checks every standing hold, running a required command where a base
/// tip has no recorded result.
pub(crate) fn refresh_baseline_holds_step(
    runtime: &OrbitRuntime,
    action: &str,
) -> Result<Value, DispatchError> {
    let refresh = runtime
        .refresh_baseline_holds(None)
        .map_err(|error| DispatchError::action_failed(action, error.to_string()))?;
    Ok(json!({
        "lifted": refresh.lifted,
        "held": refresh.held,
        "skipped": refresh.skipped,
    }))
}
