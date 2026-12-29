//! The escalation a requeue takes instead of preserving a publication the
//! next run cannot resume.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskHistoryEntry};
use orbit_types::workflow::FinalRecoveryAct;

use super::FINAL_RECOVERY_UNRESUMABLE_PUBLICATION_EVENT;
use super::plan::{Plan, RESUME_STEP, RaisedDecision, START_OVER};
use super::request::FinalRecoveryRequest;
use crate::app::port::TaskJob;
use crate::app::task::requeue::job_resume_command;
use crate::app::task::{
    OwnerSourceIdentityRefusal, RunResumableCheck, SYSTEM_ACTOR_LABEL, TaskPublicationPort,
};
use crate::runtime::Run;

/// The escalation a requeue of `task` (by `step`) takes instead when the
/// failed run published a candidate whose source the next run's
/// candidate resume would refuse: preserving it would only admit a
/// successor that fails before implementation. The plan records the
/// failed identity predicate as a typed history entry and identifies the
/// recovery route. `None` when nothing is published or the source passes.
pub(super) fn unresumable_publication(
    rt: &Run,
    task: &Task,
    request: &FinalRecoveryRequest,
    header: &str,
    step: &str,
    interrupted_publication: bool,
) -> Result<Option<Plan>, OrbitError> {
    if interrupted_publication {
        let diagnosis = format!(
            "{step} refused: the interrupted run published a candidate that a successor cannot adopt"
        );
        return Ok(Some(Plan::escalated_with_decision(
            request,
            header,
            &diagnosis,
            "",
            Some(diagnosis.clone()),
            RaisedDecision::asking_action(
                "The run was interrupted after it had published its change, so a new run cannot \
                 go on from it.",
                Some(FinalRecoveryAct::Reversible),
                START_OVER,
            )
            .with_finding(&diagnosis),
        )));
    }
    let Some(reason) = TaskJob(rt).published_requeue_identity_refusal(task, &request.run_id)?
    else {
        return Ok(None);
    };
    let diagnosis = format!(
        "{step} refused: run {} published a candidate the next run cannot resume; its \
         source fails the check candidate resume applies: {reason}",
        request.run_id
    );
    let raise = if reason == OwnerSourceIdentityRefusal::PublicationBinding {
        let owner = task.job_run_id.as_deref().unwrap_or("missing");
        RaisedDecision::keep_blocked(
            "This task's pull request belongs to an earlier run, so a new run cannot go on from it.",
            format!(
                "Look at the pull request. If it is merged already, press \"Settle merged PR\" on \
                 this task. {START_OVER}"
            ),
            Vec::new(),
        )
        .with_route(format!(
            "Keep the task blocked. Recovery run {} cannot requeue the publication bound to {owner}. \
             Once all attempts have stopped and claims have cleared, verify the open pull request \
             and its recorded head. If only the base needs updating, use `orbit.workflow` action \
             `refresh` on {} to update that pull request.",
            request.run_id, task.id
        ))
    } else {
        let resumable = TaskJob(rt).observe_run_resumable_for_final_recovery(&request.run_id);
        let resume_cmd = job_resume_command(&request.run_id);
        let (summary, human_action, route, clear_recommendation) =
            if reason == OwnerSourceIdentityRefusal::PrCheckpointMissing {
                let summary = "The run pushed its change but opened no pull request, so a new run \
                               cannot go on from it.";
                match resumable {
                    RunResumableCheck::Resumable => (
                        summary,
                        format!(
                            "The run can still be resumed with its change. To continue with that \
                             change, {RESUME_STEP}. Only if you want to start over, press \
                             \"Discard and re-implement\" on this task."
                        ),
                        format!(
                            "Run {} pushed a branch with no authenticated pull request, so a \
                             requeue cannot adopt it, but it can still be resumed from its \
                             checkpoints with `{resume_cmd}`. Without inherited source-repair \
                             input, explicit source repair cannot adopt it; the failed-open \
                             exception applies only to a source already carrying operator \
                             source-repair input and an authenticated failed pr_open attempt. \
                             Only if you want to start over instead, discard the candidate \
                             (orbit task update {} --status backlog --discard-candidate) so the \
                             next run implements fresh.",
                            request.run_id, task.id
                        ),
                        false,
                    ),
                    RunResumableCheck::Unavailable(why) => (
                        summary,
                        "Orbit could not check without side effects whether this run can be \
                         resumed. Inspect the run before discarding its change."
                            .to_string(),
                        format!(
                            "Run {} pushed a branch with no authenticated pull request, and Orbit \
                             could not check without side effects whether `{resume_cmd}` can \
                             resume it ({why}). Without inherited source-repair input, explicit \
                             source repair cannot adopt it; the failed-open exception applies \
                             only to a source already carrying operator source-repair input and \
                             an authenticated failed pr_open attempt. Inspect the run before \
                             discarding the candidate (orbit task update {} --status backlog \
                             --discard-candidate).",
                            request.run_id, task.id
                        ),
                        true,
                    ),
                    RunResumableCheck::NotResumable(_) => (
                        summary,
                        START_OVER.to_string(),
                        format!(
                            "Discard the candidate (orbit task update {} --status backlog \
                             --discard-candidate) so the next run implements fresh. This push has \
                             no authenticated pull request. Without inherited source-repair input, \
                             explicit source repair cannot adopt it; the failed-open exception \
                             applies only to a source already carrying operator source-repair \
                             input and an authenticated failed pr_open attempt.",
                            task.id
                        ),
                        false,
                    ),
                }
            } else {
                let summary = "A new run cannot go on from the change this run published.";
                match resumable {
                    RunResumableCheck::Resumable => (
                        summary,
                        format!(
                            "The run can still be resumed with its change. To continue with that \
                             change, {RESUME_STEP}. Only if you want to start over, press \
                             \"Discard and re-implement\" on this task."
                        ),
                        format!(
                            "Resume run {} from its checkpoints with `{resume_cmd}` to continue \
                             with its candidate, or repair the published candidate through \
                             explicit source repair. Only if you want to start over, discard the \
                             candidate (orbit task update {} --status backlog \
                             --discard-candidate) so the next run implements fresh.",
                            request.run_id, task.id
                        ),
                        false,
                    ),
                    RunResumableCheck::Unavailable(why) => (
                        summary,
                        "Orbit could not check without side effects whether this run can be \
                         resumed. Inspect the run before discarding its change."
                            .to_string(),
                        format!(
                            "Orbit could not check without side effects whether `{resume_cmd}` \
                             can resume run {} ({why}). Inspect the run or repair the published \
                             candidate through explicit source repair before discarding \
                             (orbit task update {} --status backlog --discard-candidate).",
                            request.run_id, task.id
                        ),
                        true,
                    ),
                    RunResumableCheck::NotResumable(_) => (
                        summary,
                        START_OVER.to_string(),
                        format!(
                            "Discard the candidate (orbit task update {} --status backlog \
                             --discard-candidate) so the next run implements fresh, or repair the \
                             published candidate through explicit source repair.",
                            task.id
                        ),
                        false,
                    ),
                }
            };
        let mut decision =
            RaisedDecision::keep_blocked(summary, human_action, Vec::new()).with_route(route);
        if clear_recommendation {
            decision.recommended = None;
        }
        decision
    }
    .with_finding(&diagnosis);
    let note = serde_json::json!({
        "source_run_id": request.run_id,
        "step": step,
        "reason": reason.code(),
    });
    let mut plan = Plan::escalated_with_decision(
        request,
        header,
        &diagnosis,
        "",
        Some(diagnosis.clone()),
        raise,
    );
    plan.history.push(
        TaskHistoryEntry::new(
            Utc::now(),
            SYSTEM_ACTOR_LABEL,
            FINAL_RECOVERY_UNRESUMABLE_PUBLICATION_EVENT,
        )
        .with_note(Some(note.to_string())),
    );
    Ok(Some(plan))
}
