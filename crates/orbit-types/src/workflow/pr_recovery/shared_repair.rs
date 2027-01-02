//! One auto-fix repair shared by pull requests that fail a required check the
//! same way [ORB-45275].
//!
//! A dependency advisory or a yanked crate breaks one required check on every
//! open pull request at once. Each pull request has its own repair ledger, so
//! each one used to repair the same failure. The first repair admitted for a
//! normalized diagnostic now leads: another pull request on the same base that
//! fails with that diagnostic, and changed none of the files it cites, records
//! a [`PrAutoFixSharedRepairHold`] and waits for the leader instead.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::auto_fix::{
    PR_AUTO_FIX_ADMITTED_EVENT, PR_AUTO_FIX_PUSHED_EVENT, PrAutoFixFailedCheck,
    PrAutoFixHeadFailure,
};
use super::base_update::PR_BASE_UPDATE_RESERVED_EVENT;
use crate::task::{TaskDecision, TaskHistoryEntry, TaskStatus};
use crate::workflow::JobRunState;

/// History event recording a failed head held for another pull request's
/// repair of the same diagnostic.
pub const PR_AUTO_FIX_SHARED_REPAIR_EVENT: &str = "pr_auto_fix_shared_repair";

/// History event recorded when completion refreshes a pull request onto its
/// base branch after a shared repair or base failure clears.
const PR_AUTO_FIX_BASE_REFRESH_EVENT: &str = "pr_auto_fix_base_refresh";

/// The admitted repair other pull requests wait for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrAutoFixLeadingRepair {
    /// The task whose ledger records the repair.
    pub task_id: String,
    pub pr_number: String,
    /// The failed head the repair was admitted for.
    pub head_sha: String,
    /// The run that admitted it, which also publishes and watches it.
    pub run_id: String,
}

/// A failed head held for a leading repair: no repair was admitted for it and
/// none of its budget was spent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrAutoFixSharedRepairHold {
    pub pr_number: String,
    pub failed_head: String,
    pub base_branch: String,
    /// The run that waits.
    pub run_id: String,
    pub leader: PrAutoFixLeadingRepair,
    /// The failed checks, with the signatures the leader was handed too.
    pub checks: Vec<PrAutoFixFailedCheck>,
}

impl PrAutoFixSharedRepairHold {
    /// Read the hold from its history entry's typed decision.
    #[must_use]
    pub fn from_entry(entry: &TaskHistoryEntry) -> Option<Self> {
        if entry.event != PR_AUTO_FIX_SHARED_REPAIR_EVENT {
            return None;
        }
        match &entry.decision {
            Some(TaskDecision::PrAutoFixSharedRepair(hold)) => Some(hold.clone()),
            _ => None,
        }
    }

    /// The newest hold of `failed_head` on `pr_number`.
    #[must_use]
    pub fn latest(
        history: &[TaskHistoryEntry],
        pr_number: &str,
        failed_head: &str,
    ) -> Option<Self> {
        history
            .iter()
            .rev()
            .filter_map(Self::from_entry)
            .find(|hold| hold.pr_number == pr_number && hold.failed_head == failed_head)
    }

    /// The newest hold of `failed_head` on `pr_number` that still stands,
    /// with no later repair admission, push, or base update/refresh entry in
    /// `history`.
    #[must_use]
    pub fn latest_standing(
        history: &[TaskHistoryEntry],
        pr_number: &str,
        failed_head: &str,
    ) -> Option<Self> {
        for entry in history.iter().rev() {
            if ends_shared_repair_hold(&entry.event) {
                return None;
            }
            if let Some(hold) = Self::from_entry(entry)
                && hold.pr_number == pr_number
                && hold.failed_head == failed_head
            {
                return Some(hold);
            }
        }
        None
    }

    /// Whether the newest shared-repair hold, repair admission, push, or
    /// base-update/refresh entry in `history` is a hold: the pull request
    /// waits now, and has neither repaired nor refreshed since. Non-repair
    /// observation and wait events leave a standing hold in place.
    #[must_use]
    pub fn stands(history: &[TaskHistoryEntry]) -> bool {
        history
            .iter()
            .rev()
            .find(|entry| {
                entry.event == PR_AUTO_FIX_SHARED_REPAIR_EVENT
                    || ends_shared_repair_hold(&entry.event)
            })
            .is_some_and(|entry| Self::from_entry(entry).is_some())
    }

    /// The one-line history note; the full record lives in the decision.
    #[must_use]
    pub fn history_note(&self) -> String {
        format!(
            "auto-fix held: pull request #{} already repairs this failure; waits for that repair",
            self.leader.pr_number
        )
    }

    /// Why completion waits, for its diagnostics.
    #[must_use]
    pub fn reason(&self) -> String {
        format!(
            "shared_repair: head {} fails with the diagnostic that pull request #{} ({}, run {}) \
             is already repairing, so no repair agent runs here",
            self.failed_head, self.leader.pr_number, self.leader.task_id, self.leader.run_id
        )
    }
}

/// How far a leading repair has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrAutoFixLeadState {
    /// Its run still repairs, validates or watches the pull request.
    Repairing,
    /// Its task is done, so the repair is on the base branch.
    Landed,
    /// Its run ended and the repair did not land.
    Ended,
}

impl PrAutoFixLeadState {
    /// Read the state from the leader's task and run; `None` for a record
    /// that no longer exists, which repairs nothing.
    #[must_use]
    pub fn of(task: Option<TaskStatus>, run: Option<JobRunState>) -> Self {
        match task {
            Some(TaskStatus::Done) => Self::Landed,
            Some(status) if status.is_terminal() => Self::Ended,
            None => Self::Ended,
            Some(_) => match run {
                Some(state) if !state.is_terminal() => Self::Repairing,
                _ => Self::Ended,
            },
        }
    }
}

/// A repair admitted for a failure outside its own candidate, which can lead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrAutoFixLead {
    pub admitted_at: DateTime<Utc>,
    pub repair: PrAutoFixLeadingRepair,
    pub failure: PrAutoFixHeadFailure,
}

impl PrAutoFixLead {
    /// Whether this repair was handed every diagnostic of `failure`, for the
    /// same base branch.
    fn covers(&self, failure: &PrAutoFixHeadFailure) -> bool {
        failure.base_branch.is_some()
            && failure.base_branch == self.failure.base_branch
            && failure.checks.iter().all(|check| {
                self.failure
                    .checks
                    .iter()
                    .any(|led| led.same_failure(check))
            })
    }

    /// The order repairs lead in. The task id settles a shared instant, so
    /// two pull requests never wait for each other.
    fn rank(&self) -> (DateTime<Utc>, &str) {
        (self.admitted_at, self.repair.task_id.as_str())
    }
}

/// What another pull request's repair means for a failed head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrAutoFixSharedRepair {
    /// Another pull request is repairing this failure; wait for it.
    Wait(PrAutoFixSharedRepairHold),
    /// The repair this head waited for landed; refresh the head onto the base.
    Landed(PrAutoFixSharedRepairHold),
}

/// Every repair in `history` of `task_id` that can lead, oldest first. The
/// head failure is recorded only when its repair was admitted. A pull request
/// that waits for another one's repair leads nothing meanwhile, so two pull
/// requests that each repaired what the other fails now never wait for each
/// other.
#[must_use]
pub fn pr_auto_fix_leads(task_id: &str, history: &[TaskHistoryEntry]) -> Vec<PrAutoFixLead> {
    if PrAutoFixSharedRepairHold::stands(history) {
        return Vec::new();
    }
    history
        .iter()
        .filter_map(|entry| {
            let failure = PrAutoFixHeadFailure::from_entry(entry)?;
            failure.can_share_repair().then(|| PrAutoFixLead {
                admitted_at: entry.at,
                repair: PrAutoFixLeadingRepair {
                    task_id: task_id.to_string(),
                    pr_number: failure.pr_number.clone(),
                    head_sha: failure.failed_head.clone(),
                    run_id: failure.run_id.clone(),
                },
                failure,
            })
        })
        .collect()
}

/// Decide whether `failure`, read on the head of a pull request whose ledger
/// is `history`, shares a repair in `others`; `None` leaves it to the pull
/// request's own ledger.
///
/// The earliest covering repair still running leads. A pull request whose own
/// earlier repair of the failure still runs is that leader and never waits. A
/// failure that cites a file its candidate changed, or that has no diagnostic,
/// shares nothing. Call this under the lock every leading admission takes, so
/// one of several pull requests freed by an ended leader becomes the next one.
/// `landed_repair_applied` says the head already contains what a landed leader
/// put on the base, so a refresh would change nothing.
#[must_use]
pub fn decide_shared_repair(
    failure: &PrAutoFixHeadFailure,
    task_id: &str,
    history: &[TaskHistoryEntry],
    others: &[PrAutoFixLead],
    landed_repair_applied: bool,
    state: &dyn Fn(&PrAutoFixLeadingRepair) -> PrAutoFixLeadState,
) -> Option<PrAutoFixSharedRepair> {
    if !failure.can_share_repair() {
        return None;
    }
    let base_branch = failure.base_branch.clone()?;
    if !landed_repair_applied
        && let Some(hold) =
            PrAutoFixSharedRepairHold::latest(history, &failure.pr_number, &failure.failed_head)
        && state(&hold.leader) == PrAutoFixLeadState::Landed
    {
        return Some(PrAutoFixSharedRepair::Landed(hold));
    }
    let running = |lead: &&PrAutoFixLead| {
        lead.covers(failure) && state(&lead.repair) == PrAutoFixLeadState::Repairing
    };
    let own = pr_auto_fix_leads(task_id, history);
    let own = own
        .iter()
        .filter(|lead| lead.repair.pr_number == failure.pr_number)
        .filter(running)
        .min_by_key(|lead| lead.rank());
    let leader = others
        .iter()
        .filter(|lead| lead.repair.pr_number != failure.pr_number)
        .filter(running)
        .min_by_key(|lead| lead.rank())?;
    if own.is_some_and(|own| own.rank() < leader.rank()) {
        return None;
    }
    Some(PrAutoFixSharedRepair::Wait(PrAutoFixSharedRepairHold {
        pr_number: failure.pr_number.clone(),
        failed_head: failure.failed_head.clone(),
        base_branch,
        run_id: failure.run_id.clone(),
        leader: leader.repair.clone(),
        checks: failure.checks.clone(),
    }))
}

/// Whether `event` represents an actual repair, push, or base update/refresh
/// that ends a standing shared-repair hold. Non-repair observation and wait
/// events (such as read deferrals, out-of-run hand-back starts, and base-red
/// holds) do not end a hold.
fn ends_shared_repair_hold(event: &str) -> bool {
    matches!(
        event,
        PR_AUTO_FIX_ADMITTED_EVENT
            | PR_AUTO_FIX_PUSHED_EVENT
            | PR_AUTO_FIX_BASE_REFRESH_EVENT
            | PR_BASE_UPDATE_RESERVED_EVENT
    )
}
