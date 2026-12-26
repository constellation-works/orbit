//! The escalation a requeue takes instead of preserving a publication the
//! next run cannot resume.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskHistoryEntry};
use orbit_types::workflow::FinalRecoveryAct;

use super::FINAL_RECOVERY_UNRESUMABLE_PUBLICATION_EVENT;
use super::plan::{Plan, RaisedDecision, START_OVER};
use super::request::FinalRecoveryRequest;
use crate::app::port::TaskJob;
use crate::app::task::{OwnerSourceIdentityRefusal, SYSTEM_ACTOR_LABEL, TaskPublicationPort};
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
        let (summary, route) = if reason == OwnerSourceIdentityRefusal::PrCheckpointMissing {
            (
                "The run pushed its change but opened no pull request, so a new run cannot go on \
                 from it.",
                format!(
                    "Discard the candidate (orbit task update {} --status backlog --discard-candidate) \
             so the next run implements fresh. This push has no authenticated pull request. \
             Without inherited source-repair input, explicit source repair cannot adopt it; \
             the failed-open exception applies only to a source already carrying operator \
             source-repair input and an authenticated failed pr_open attempt.",
                    task.id
                ),
            )
        } else {
            (
                "A new run cannot go on from the change this run published.",
                format!(
                    "Discard the candidate (orbit task update {} --status backlog --discard-candidate) \
             so the next run implements fresh, or repair the published candidate through \
             explicit source repair.",
                    task.id
                ),
            )
        };
        RaisedDecision::asking_action(summary, Some(FinalRecoveryAct::Reversible), START_OVER)
            .with_route(route)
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
