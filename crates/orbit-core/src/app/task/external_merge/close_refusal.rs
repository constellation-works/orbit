//! Why a task whose execution claim another machine holds cannot close yet.
//!
//! Closing never settles or cancels such a claim. This module names the
//! blocker the owner recorded (the claim, its handoff, its landing and the
//! task's history) with its supported next step. The closer asks the forge
//! once, before it takes the task's write lock, whether a handed-off pull
//! request merged: the owner cannot record that on a task whose claim is still
//! open. Nothing here is a guess: a claim bound to a run is not proof that the
//! run is alive, and a merge the forge did not report is not called one.

use orbit_common::OrbitError;
use orbit_store::contract::{ClaimInspection, ExecutionClaimPhase};
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::UnmetCriteriaReport;

use super::candidate::{self, RevokedHandoff};
use super::handoff::verify_merged_handoff;
use crate::app::task::{self, execution_claim_phase_label};
use crate::runtime::task_pr_forge::MergedPullRequest;
use crate::runtime::{Run, Stored};

/// What the forge said about one handoff's pull request before the closer took
/// the task's write lock. It speaks only for that claim and handoff.
pub(crate) struct ObservedHandoffMerge {
    claim_id: String,
    handoff_id: String,
    pull_request: u64,
    merge: Result<Option<ObservedMerge>, OrbitError>,
}

impl ObservedHandoffMerge {
    fn is_of(&self, handoff: &RevokedHandoff) -> bool {
        self.claim_id == handoff.claim_id
            && self.handoff_id == handoff.handoff_id
            && self.pull_request == handoff.pull_request
    }
}

/// A merged pull request, and why it is not proven to be what was accepted.
struct ObservedMerge {
    merged: MergedPullRequest,
    unproven: Option<String>,
}

impl ObservedMerge {
    /// Judge `merged` by the rule settlement applies: into the landing branch
    /// and, for a handoff that still holds completion authority, at the
    /// accepted candidate or a clean base update of it.
    fn judge(rt: &Run, handoff: &RevokedHandoff, merged: MergedPullRequest) -> Self {
        let unproven = if merged.base_branch != handoff.landing_branch {
            Some(format!("its landing branch is {}", handoff.landing_branch))
        } else {
            handoff
                .candidate
                .as_ref()
                .and_then(|candidate| verify_merged_handoff(rt, candidate, &merged).err())
                .map(|error| error.to_string())
        };
        Self { merged, unproven }
    }
}

/// Ask the forge about the pull request of task `id`'s stopped or revoked
/// handoff, or `None` when no other machine holds such a claim. Only a close
/// that will be refused asks, so an ordinary close makes no forge call.
pub(crate) fn observe_foreign_handoff_merge(
    rt: &Run,
    id: &str,
) -> Result<Option<ObservedHandoffMerge>, OrbitError> {
    let task = task::get_task(rt.stored(), id)?;
    let claims = task::inspect_task_execution_claims(rt.stored(), id)?;
    let held_here = |claim: &ClaimInspection| {
        claim.bound_run.as_ref().is_some_and(|run| {
            rt.stored().automation_machine_identity() == Some(run.machine_id.as_str())
        })
    };
    if claims
        .iter()
        .any(|claim| claim.claim.phase.is_unsettled() && held_here(claim))
    {
        return Ok(None);
    }
    let Ok(Some(handoff)) =
        candidate::revoked_handoff_with_claims(rt.stored(), &task, Some(&claims))
    else {
        return Ok(None);
    };
    let merge = rt
        .host()
        .task_pr_forge()
        .merged_pull_request(&rt.base().paths().repo_root, handoff.pull_request)
        .map(|merged| merged.map(|merged| ObservedMerge::judge(rt, &handoff, merged)));
    Ok(Some(ObservedHandoffMerge {
        claim_id: handoff.claim_id,
        handoff_id: handoff.handoff_id,
        pull_request: handoff.pull_request,
        merge,
    }))
}

/// The refusal of closing `task` as `target` while `claim`, which this machine
/// does not hold, is unsettled. `observed` is what the forge said before the
/// caller took the task's write lock; the claim is read again here.
pub(crate) fn foreign_claim_close_refusal(
    rt: &Stored,
    task: &Task,
    claim: &ClaimInspection,
    target: TaskStatus,
    observed: Option<&ObservedHandoffMerge>,
) -> OrbitError {
    let claims = std::slice::from_ref(claim);
    let changed = || "its claim changed while it was read; refresh and try again".to_string();
    let detail = if claim.claim.phase != ExecutionClaimPhase::HandedOff {
        unfinished_claim(claim)
    } else {
        match candidate::revoked_handoff_with_claims(rt, task, Some(claims)) {
            Ok(Some(handoff)) => match observed {
                Some(observed) if observed.is_of(&handoff) => {
                    ended_handoff(rt, task, claim, &handoff, target, &observed.merge)
                }
                _ => changed(),
            },
            Ok(None) => changed(),
            Err(reason) => reason,
        }
    };
    OrbitError::InvalidInput(format!("Task {} cannot close yet: {detail}.", task.id))
}

/// The machine that holds `claim`: its recorded name, else its ID.
fn holder(claim: &ClaimInspection) -> &str {
    let location = &claim.claim.executed_on;
    location
        .machine_name
        .as_deref()
        .unwrap_or(&location.machine_id)
}

/// When the owner last recorded anything about `claim`, to the minute.
fn last_update(claim: &ClaimInspection) -> String {
    chrono::DateTime::parse_from_rfc3339(&claim.updated_at).map_or_else(
        |_| claim.updated_at.clone(),
        |at| at.to_utc().format("%Y-%m-%d %H:%M UTC").to_string(),
    )
}

/// A claim with no accepted handoff. The owner cannot see whether its run is
/// alive, so the message says what is recorded and where to look.
fn unfinished_claim(claim: &ClaimInspection) -> String {
    let phase = execution_claim_phase_label(claim.claim.phase);
    let held = match (&claim.claim.phase, &claim.bound_run) {
        (ExecutionClaimPhase::RepairPending, _) => {
            "its landing stopped and its claim waits for a repair run".to_string()
        }
        (_, Some(run)) => format!(
            "run {} on {} holds its claim (phase {phase}, last updated {}), and this machine \
             cannot see whether that run is still working. Check it there: let it finish, or \
             cancel it on that machine",
            run.run_id,
            holder(claim),
            last_update(claim),
        ),
        (_, None) => format!(
            "{} holds its claim (phase {phase}, last updated {}) and has bound no run to it, so \
             whether work started is unknown. Check that machine",
            holder(claim),
            last_update(claim),
        ),
    };
    format!(
        "{held}. If the attempt is over, recover the claim with {}, then close the task",
        recover_command(claim, TaskStatus::Blocked),
    )
}

/// A handoff whose owner landing stopped, or whose completion authority was
/// revoked. The follower's work is over, so nothing there is left to stop.
fn ended_handoff(
    rt: &Stored,
    task: &Task,
    claim: &ClaimInspection,
    handoff: &RevokedHandoff,
    target: TaskStatus,
    merge: &Result<Option<ObservedMerge>, OrbitError>,
) -> String {
    let number = handoff.pull_request;
    let delivered = format!(
        "{} already handed off pull request #{number}, so there is no run to stop",
        holder(claim)
    );
    let landing = match merge {
        Ok(Some(observed)) => format!(
            "#{number} merged into {} as {}",
            observed.merged.base_branch, observed.merged.merge_commit
        ),
        Ok(None) => format!("#{number} has not merged"),
        Err(error) => format!("Orbit could not check whether #{number} merged ({error})"),
    };
    if target != TaskStatus::Done {
        return format!(
            "{delivered}. {landing}. Its claim is still open: {}. To close the task as {target}, \
             recover the claim on this owner with {}",
            handoff.handoff_landing_refusal(rt, task),
            recover_command(claim, target),
        );
    }
    let history = match task::get_task_history(rt, &task.id) {
        Ok(history) => history,
        Err(error) => {
            return format!("{delivered}. {landing}. Its history cannot be read: {error}");
        }
    };
    let owed = owed_criteria(&history);
    let hold = candidate::handed_off_criteria_hold(&history, task, handoff);
    let unmeasured = measurement_hold(rt, &task.id, &history, hold.is_some());
    // The delivery decides first: accepting a shortfall completes the task,
    // which only a merge proven to be the accepted work may do.
    let next = match (merge, hold) {
        (
            Ok(Some(ObservedMerge {
                unproven: Some(why),
                ..
            })),
            _,
        ) => format!(
            "That merge is not proven to deliver the accepted work: {why}. Inspect it with `orbit \
             task reconcile-review inspect {}` before closing the task{owed}",
            task.id
        ),
        // As in settlement, an owed measurement precedes the unmet report:
        // no shortfall can be accepted while completion still refuses.
        (Ok(Some(_)), _) if unmeasured.is_some() => {
            format!("{}{owed}", unmeasured.unwrap_or_default())
        }
        (Ok(Some(_)), Some(hold)) => format!("The task is {hold}{owed}"),
        (Ok(Some(_)), None) => format!(
            "Run `orbit task settle-merged {}` on this owner: it checks that merge and completes \
             the task, or says why not",
            task.id
        ),
        (Ok(None), _) => format!(
            "The task waits because {}{owed}",
            handoff.handoff_landing_refusal(rt, task)
        ),
        (Err(_), _) => format!(
            "If it has, `orbit task settle-merged {}` on this owner completes the task or says \
             why not. If it has not, {}{owed}",
            task.id,
            handoff.handoff_landing_refusal(rt, task)
        ),
    };
    format!("{delivered}. {landing}. {next}")
}

/// Why `task_id` cannot complete yet for lack of a post-deploy measurement,
/// or `None` when none is owed. The operator can record the result while the
/// `handed_off` claim stays open, then settle or follow up on any remaining
/// shortfall.
fn measurement_hold(
    rt: &Stored,
    task_id: &str,
    history: &[TaskHistoryEntry],
    has_criteria_hold: bool,
) -> Option<String> {
    let outstanding = match task::outstanding_owed_criteria(rt, task_id, None) {
        Ok(outstanding) => outstanding,
        Err(error) => {
            return Some(format!(
                "The task is held because its owed measurements cannot be read: {error}"
            ));
        }
    };
    if outstanding.is_empty() {
        return None;
    }
    let noun = if outstanding.len() == 1 {
        "criterion"
    } else {
        "criteria"
    };
    let list =
        |item: fn(&usize) -> String| outstanding.iter().map(item).collect::<Vec<_>>().join(", ");
    Some(format!(
        "The task is held: a post-deploy measurement is still needed for {noun} {}. Measure on \
         the deployed build, and record each result on this owner as a task comment whose first \
         line is {}, with the evidence below it. {}",
        list(ToString::to_string),
        list(|criterion| format!("`post-deploy: met {criterion}`")),
        after_measurement(task_id, history, has_criteria_hold),
    ))
}

/// What completes or resolves the task once its measurements are recorded.
fn after_measurement(
    task_id: &str,
    history: &[TaskHistoryEntry],
    has_criteria_hold: bool,
) -> String {
    if !has_criteria_hold {
        return format!(
            "Then run `orbit task settle-merged {task_id}` on this owner to complete the task"
        );
    }
    match UnmetCriteriaReport::current_unmet(history) {
        Ok(None) => format!(
            "Then run `orbit task settle-merged {task_id}` on this owner to complete the task"
        ),
        Ok(Some(_)) => "After that, the shortfall named here still holds settlement: close the \
                        task again for the recovery command to accept it, or recover the claim \
                        with `--status blocked` or `--status backlog` to follow it up"
            .to_string(),
        Err(reason) => format!(
            "After that, a report of unmet criteria that cannot be read ({reason}) still holds \
             settlement: close the task again for the recovery command to accept it, or recover \
             the claim with `--status blocked` to diagnose it"
        ),
    }
}

/// The proof each unmet or partial criterion still lacks, as the implementer
/// reported it; empty when the report names none or cannot be read.
fn owed_criteria(history: &[TaskHistoryEntry]) -> String {
    let Ok(Some(report)) = UnmetCriteriaReport::current_unmet(history) else {
        return String::new();
    };
    let missing = report
        .criteria
        .iter()
        .map(|entry| {
            let owed = entry
                .owed_to
                .map(|owed| format!(", owed to {}", owed.as_str()))
                .unwrap_or_default();
            format!(
                "criterion {} ({}{owed}): {}",
                entry.criterion,
                entry.status.as_str(),
                entry.reason
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    format!(". Still missing: {missing}")
}

fn recover_command(claim: &ClaimInspection, target: TaskStatus) -> String {
    format!(
        "`orbit task recover-claim {} --phase {} --status {target} --reason <reason> --request \
         <key>`",
        claim.claim.claim_id,
        execution_claim_phase_label(claim.claim.phase),
    )
}
