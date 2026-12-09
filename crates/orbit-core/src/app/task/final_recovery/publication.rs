//! The escalation a requeue takes instead of preserving a publication the
//! next run cannot resume.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskHistoryEntry};
use orbit_types::workflow::FinalRecoveryAct;

use super::FINAL_RECOVERY_UNRESUMABLE_PUBLICATION_EVENT;
use super::plan::Plan;
use super::request::FinalRecoveryRequest;
use crate::OrbitRuntime;
use crate::app::task::{SYSTEM_ACTOR_LABEL, TaskPublicationPort};

/// The escalation a requeue of `task` (by `step`) takes instead when the
/// failed run published a candidate whose source the next run's
/// candidate resume would refuse: preserving it would only admit a
/// successor that fails before implementation. The plan records the
/// failed identity predicate as a typed history entry and asks for a
/// discard. `None` when nothing is published or the source passes.
pub(super) fn unresumable_publication(
    rt: &OrbitRuntime,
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
        return Ok(Some(Plan::escalated_asking_action(
            request,
            header,
            &diagnosis,
            "",
            Some(diagnosis.clone()),
            &diagnosis,
            (
                Some(FinalRecoveryAct::Reversible),
                "Resume the interrupted run after its worker stops, or explicitly discard the candidate.",
            ),
        )));
    }
    let Some(reason) =
        crate::app::port::TaskJob(rt).published_requeue_identity_refusal(task, &request.run_id)?
    else {
        return Ok(None);
    };
    let diagnosis = format!(
        "{step} refused: run {} published a candidate the next run cannot resume; its \
         source fails the check candidate resume applies: {reason}",
        request.run_id
    );
    let human_action =
        if reason == crate::app::task::OwnerSourceIdentityRefusal::PrCheckpointMissing {
            format!(
                "Discard the candidate (orbit task update {} --status backlog --discard-candidate) \
             so the next run implements fresh. This push has no authenticated pull request. \
             Without inherited source-repair input, explicit source repair cannot adopt it; \
             the failed-open exception applies only to a source already carrying operator \
             source-repair input and an authenticated failed pr_open attempt.",
                task.id
            )
        } else {
            format!(
                "Discard the candidate (orbit task update {} --status backlog --discard-candidate) \
             so the next run implements fresh, or repair the published candidate through \
             explicit source repair.",
                task.id
            )
        };
    let note = serde_json::json!({
        "source_run_id": request.run_id,
        "step": step,
        "reason": reason.code(),
    });
    let mut plan = Plan::escalated_asking_action(
        request,
        header,
        &diagnosis,
        "",
        Some(diagnosis.clone()),
        &diagnosis,
        (Some(FinalRecoveryAct::Reversible), &human_action),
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
