use chrono::Utc;
use orbit_common::OrbitError;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_types::task::{TaskDecision, TaskHistoryEntry};
use orbit_types::workflow::{
    PR_AUTO_FIX_BUDGET, PR_AUTO_FIX_OUT_OF_RUN_EVENT, PrAutoFixBlocker, PrAutoFixClaim,
    PrAutoFixDecision, PrAutoFixOutOfRunStart, PrAutoFixSharedRepairHold,
    decide_pr_auto_fix_settled, pr_auto_fix_attempts, pr_auto_fix_out_of_run_starts,
};

use super::admission::{pr_auto_fix_budget, pr_auto_fix_spent};
use super::adoption::Verdict;
use crate::app::task::EngineHostPort;
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::runtime::Run;

/// Record `start` in the task's history, which bounds later passes: the
/// decision, beside the same fields as the JSON note older readers parse. A
/// lost record is logged: the resumed run's own ledger admission still
/// bounds its repair.
pub(super) fn record_out_of_run_start(rt: &Run, task_id: &str, start: &PrAutoFixOutOfRunStart) {
    let result = serde_json::to_string(start)
        .map_err(|error| OrbitError::Execution(error.to_string()))
        .and_then(|note| {
            rt.engine_host()
                .apply_task_automation_update(
                    task_id,
                    TaskAutomationUpdate {
                        append_history: vec![
                            TaskHistoryEntry::new(
                                Utc::now(),
                                SYSTEM_ACTOR_LABEL,
                                PR_AUTO_FIX_OUT_OF_RUN_EVENT,
                            )
                            .with_note(Some(note))
                            .with_decision(Some(
                                TaskDecision::PrAutoFixOutOfRunStart(start.clone()),
                            )),
                        ],
                        ..TaskAutomationUpdate::default()
                    },
                )
                .map(|_| ())
        });
    if let Err(error) = result {
        tracing::warn!(
            target: "orbit.core.drain",
            task_id = %task_id,
            resumed_run_id = %start.resumed_run_id,
            error = %error,
            "could not record the out-of-run auto-fix in task history",
        );
    }
}

/// The repair attempts `pr_number` has spent and has left, for a skip's
/// detail, or why the ledger evidence is unavailable when it cannot be read.
/// Spent counts the watcher's admitted attempts and the source repairs
/// reserved against the same budget.
pub(super) fn budget_note(
    history: Result<&[TaskHistoryEntry], &OrbitError>,
    pr_number: &str,
) -> String {
    let budget = PR_AUTO_FIX_BUDGET;
    let spent = match history {
        Ok(entries) => pr_auto_fix_spent(entries, pr_number),
        Err(error) => return unavailable_budget_note(error),
    };
    match spent {
        Ok(spent) if spent >= budget => {
            format!("repair budget spent: {spent} of {budget} attempts used, none remain")
        }
        Ok(spent) => format!(
            "repair attempts: {spent} of {budget} spent, {} remaining",
            budget - spent
        ),
        Err(error) => unavailable_budget_note(&error),
    }
}

fn unavailable_budget_note(error: &OrbitError) -> String {
    format!("repair attempts unavailable: task ledger unreadable: {error}")
}

/// `Err` with the skip when the pull request's ledger would not admit a
/// repair of `head_sha` for `blocker`, or an out-of-run auto-fix already
/// resumed delivery for it without recording an attempt, or for as many heads
/// as the budget allows. A repair that published nothing leaves its head
/// repairable while the budget lasts: the next run's watcher admits another
/// attempt on it. A start whose run only waited for another pull request's
/// repair counts for neither. A held hand-back without a blocker repairs nothing, so it
/// spends none of this budget (`held` bounds those). A ledger entry that
/// cannot be read is the skip `store_unreadable`.
pub(super) fn ledger_admits(
    history: &[TaskHistoryEntry],
    pr_number: &str,
    head_sha: &str,
    blocker: PrAutoFixBlocker,
) -> Result<(), Verdict> {
    let budget = pr_auto_fix_budget(history, pr_number).map_err(unreadable)?;
    let attempts = pr_auto_fix_attempts(history, pr_number).map_err(unreadable)?;
    let claim = PrAutoFixClaim {
        pr_number,
        head_sha,
        blocker,
        run_id: "",
    };
    // The pass found nothing of the task live, so every earlier attempt's run
    // has ended.
    match decide_pr_auto_fix_settled(&attempts, &claim, budget, "", "", &|_| true) {
        PrAutoFixDecision::Admit(_) | PrAutoFixDecision::Continue(_) => {}
        PrAutoFixDecision::Duplicate(previous) => {
            return Err(Verdict::Skip(
                "already_repaired",
                format!(
                    "run {} already repaired {} on {head_sha}",
                    previous.run_id,
                    blocker.as_str(),
                ),
            ));
        }
        PrAutoFixDecision::Exhausted(_) => {
            let spent = pr_auto_fix_spent(history, pr_number).map_err(unreadable)?;
            return Err(Verdict::Skip(
                "budget_exhausted",
                format!("#{pr_number} spent its {spent} auto-fix repairs, so no attempt remains"),
            ));
        }
    }
    let starts: Vec<_> = pr_auto_fix_out_of_run_starts(history, pr_number)
        .map_err(unreadable)?
        .into_iter()
        .filter(|start| start.blocker.is_some())
        .filter(|start| {
            !history
                .iter()
                .filter_map(PrAutoFixSharedRepairHold::from_entry)
                .any(|hold| {
                    hold.run_id == start.resumed_run_id
                        && hold.pr_number == pr_number
                        && hold.failed_head == start.head_sha
                })
        })
        .collect();
    // A resume that admitted an attempt on this head and blocker repaired (or
    // tried to); only one that died before admitting any must not be repeated.
    if let Some(start) = starts.iter().find(|start| {
        start.head_sha == head_sha
            && start.blocker == Some(blocker)
            && !attempts.iter().any(|attempt| {
                attempt.head_sha == head_sha
                    && attempt.blocker == blocker
                    && attempt.run_id == start.resumed_run_id
            })
    }) {
        return Err(Verdict::Skip(
            "already_started",
            format!(
                "run {} already resumed delivery to repair {} on {head_sha} and has not yet \
                 admitted an attempt",
                start.resumed_run_id,
                blocker.as_str()
            ),
        ));
    }
    if u32::try_from(starts.len()).unwrap_or(u32::MAX) >= budget {
        return Err(Verdict::Skip(
            "budget_exhausted",
            format!(
                "#{pr_number} was handed back to delivery {} times, its auto-fix budget",
                starts.len()
            ),
        ));
    }
    Ok(())
}

/// The skip of a pull request whose ledger cannot be read.
fn unreadable(error: impl std::fmt::Display) -> Verdict {
    Verdict::Skip("store_unreadable", error.to_string())
}
