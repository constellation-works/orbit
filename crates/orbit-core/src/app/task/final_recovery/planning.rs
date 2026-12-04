//! Decides what a final-recovery decision does to its task: the planned write
//! each decision resolves to, and the guards that refuse a decision or a
//! requeue it may not take.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus, decision_option_answers};
use orbit_types::workflow::{FinalRecoveryDecision, TransientInfraBlock};

use super::FINAL_RECOVERY_REQUEUED_EVENT;
use super::apply::recent_requeues;
use super::mechanical::{FrictionRef, plan_friction_reported, plan_rerun_ci, plan_resume_run};
use super::plan::{
    ARCHIVED_EVENT, FINAL_RECOVERY_COMPLETED_EVENT, Plan, REJECTED_EVENT, RaisedDecision,
    comment_header,
};
use super::request::{
    FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest, TERMINAL_REFUSAL_MARK,
};
use super::revision::FinalRecoveryTaskRevision;
use super::verify::verify_on_base;
use crate::OrbitRuntime;
use crate::app::task::{SYSTEM_ACTOR_LABEL, TaskPublicationPort};

pub(super) fn plan(
    rt: &OrbitRuntime,
    task: &Task,
    request: &FinalRecoveryRequest,
    decision: &FinalRecoveryDecision,
    infra: Option<&TransientInfraBlock>,
) -> Result<Plan, OrbitError> {
    let header = comment_header(request, decision);
    Ok(match decision {
        FinalRecoveryDecision::Resume { step_id, .. } => {
            return Err(OrbitError::Execution(format!(
                "final recovery resume from `{step_id}` is applied by the workflow engine"
            )));
        }
        FinalRecoveryDecision::CompleteNoDiff {
            evidence_commit,
            rationale,
        } => match verify_on_base(
            rt.env(),
            &request.repo_root,
            &request.base_ref,
            evidence_commit,
        ) {
            Ok(commit) => {
                let status = match request.completion {
                    FinalRecoveryCompletion::Review => TaskStatus::Review,
                    FinalRecoveryCompletion::Done => TaskStatus::Done,
                };
                let note = format!(
                    "final recovery (run_id={}): covering commit {commit} is reachable from \
                     '{}'",
                    request.run_id, request.base_ref
                );
                let execution_summary = task.execution_summary.trim().is_empty().then(|| {
                    format!(
                        "Outcome: success\nAlready delivered on '{}' by {commit} \
                         (verified by final recovery, run_id={}).\n{}",
                        request.base_ref,
                        request.run_id,
                        rationale.trim()
                    )
                });
                Plan {
                    status,
                    event: FINAL_RECOVERY_COMPLETED_EVENT,
                    note,
                    comment: format!(
                        "{header} outcome=completed status={status}\n\
                     evidence_commit: {commit}\nbase_ref: {}\nrationale: {}",
                        request.base_ref,
                        rationale.trim()
                    ),
                    execution_summary,
                    outcome: FinalRecoveryOutcome::Completed {
                        status,
                        evidence_commit: commit,
                    },
                    infra: None,
                    readmitted: false,
                    history: Vec::new(),
                    raise: None,
                }
            }
            Err(reason) => {
                let reason = format!("complete_no_diff refused: {reason}");
                Plan::escalated_asking_action(
                    request,
                    &header,
                    &reason,
                    &format!(
                        "evidence_commit: {}\nrationale: {}",
                        evidence_commit.trim(),
                        rationale.trim()
                    ),
                    Some(reason.clone()),
                    &reason,
                    &format!(
                        "Find the commit that delivers this task on '{}', or move the task \
                         by hand.",
                        request.base_ref
                    ),
                )
            }
        },
        FinalRecoveryDecision::Reject { reason, evidence } => Plan {
            status: TaskStatus::Rejected,
            event: REJECTED_EVENT,
            note: format!(
                "final recovery (run_id={}): {}",
                request.run_id,
                reason.trim()
            ),
            comment: format!(
                "{header} outcome=rejected\nreason: {}\nevidence: {}",
                reason.trim(),
                evidence.trim()
            ),
            execution_summary: None,
            outcome: FinalRecoveryOutcome::Rejected,
            infra: None,
            readmitted: false,
            history: Vec::new(),
            raise: None,
        },
        FinalRecoveryDecision::Archive { reason } => Plan {
            status: TaskStatus::Archived,
            event: ARCHIVED_EVENT,
            note: format!(
                "final recovery (run_id={}): {}",
                request.run_id,
                reason.trim()
            ),
            comment: format!("{header} outcome=archived\nreason: {}", reason.trim()),
            execution_summary: None,
            outcome: FinalRecoveryOutcome::Archived,
            infra: None,
            readmitted: false,
            history: Vec::new(),
            raise: None,
        },
        FinalRecoveryDecision::Requeue { reason } => {
            let bound = request.requeue_bound;
            let recent = recent_requeues(rt, &task.id, bound.window)?;
            if recent >= bound.max_requeues {
                let limit = format!(
                    "requeue refused: final recovery already requeued this task {recent} \
                     time(s) in the last {} hour(s) (limit {})",
                    bound.window.num_hours(),
                    bound.max_requeues
                );
                Plan::escalated_asking_action(
                    request,
                    &header,
                    &limit,
                    &format!("requeue_reason: {}", reason.trim()),
                    Some(limit.clone()),
                    &limit,
                    "The failure keeps recurring; fix its cause before moving the task back \
                     to backlog.",
                )
            } else if let Some(plan) =
                unresumable_publication(rt, task, request, &header, "requeue")?
            {
                plan
            } else {
                Plan {
                    status: TaskStatus::Backlog,
                    event: FINAL_RECOVERY_REQUEUED_EVENT,
                    note: format!(
                        "final recovery (run_id={}): {}",
                        request.run_id,
                        reason.trim()
                    ),
                    comment: format!(
                        "{header} outcome=requeued requeue={} of {} per {} hour(s)\n\
                         reason: {}",
                        recent + 1,
                        bound.max_requeues,
                        bound.window.num_hours(),
                        reason.trim()
                    ),
                    execution_summary: None,
                    outcome: FinalRecoveryOutcome::Requeued,
                    infra: None,
                    readmitted: false,
                    history: Vec::new(),
                    raise: None,
                }
            }
        }
        FinalRecoveryDecision::ResumeRun { run_id, reason } => {
            plan_resume_run(rt, task, request, &header, run_id.trim(), reason)
        }
        FinalRecoveryDecision::RerunCi { head_sha, reason } => {
            plan_rerun_ci(rt, task, request, &header, head_sha.trim(), reason)
        }
        FinalRecoveryDecision::FrictionReported {
            friction_id,
            friction_title,
            friction_body,
            human_action,
            summary,
        } => {
            let friction = match (friction_id, friction_title, friction_body) {
                (Some(id), _, _) if !id.trim().is_empty() => FrictionRef::Existing(id.trim()),
                (_, Some(title), Some(body)) => FrictionRef::File {
                    title: title.trim(),
                    body: body.trim(),
                },
                _ => {
                    return Err(OrbitError::Execution(
                        "friction_reported reached the applier without a friction".to_string(),
                    ));
                }
            };
            plan_friction_reported(
                rt,
                task,
                request,
                &header,
                friction,
                human_action,
                summary.as_deref(),
            )
        }
        FinalRecoveryDecision::Decide {
            summary,
            options,
            recommended,
        } => {
            let answers = decision_option_answers(options, *recommended).map_err(|error| {
                OrbitError::InvalidInput(format!("final recovery decide: {error}"))
            })?;
            let recommended_id = recommended.to_string();
            Plan::escalated_with_decision(
                request,
                &header,
                summary.trim(),
                "",
                None,
                RaisedDecision {
                    summary: summary.trim().to_string(),
                    answers,
                    recommended: Some(recommended_id),
                    human_action: None,
                    comment_head: String::new(),
                },
            )
        }
        FinalRecoveryDecision::Escalate {
            diagnosis,
            human_action,
            summary,
        } => match infra {
            // The engine classified the failure; the block names its
            // condition so a passing probe requeues it.
            Some(infra) => Plan {
                infra: Some(infra.clone()),
                ..Plan::escalated(
                    request,
                    &header,
                    diagnosis.trim(),
                    &format!("human_action: {}", human_action.trim()),
                    Some(format!(
                        "blocked on transient infrastructure ({})",
                        infra.class.as_str()
                    )),
                )
            },
            None => Plan::escalated_asking_action(
                request,
                &header,
                diagnosis.trim(),
                "",
                None,
                summary
                    .as_deref()
                    .unwrap_or_else(|| first_sentences(diagnosis)),
                human_action,
            ),
        },
    })
}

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
) -> Result<Option<Plan>, OrbitError> {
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
    let human_action = if reason
        == crate::application::contracts::OwnerSourceIdentityRefusal::PrCheckpointMissing
    {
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
        &human_action,
    );
    plan.history.push(TaskHistoryEntry {
        at: Utc::now(),
        by: SYSTEM_ACTOR_LABEL.to_string(),
        event: super::FINAL_RECOVERY_UNRESUMABLE_PUBLICATION_EVENT.to_string(),
        note: Some(note.to_string()),
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: None,
        surface: None,
        caller: None,
    });
    Ok(Some(plan))
}

/// The opening of `text` for a card: its first two sentences, at most 280
/// characters.
fn first_sentences(text: &str) -> &str {
    let text = text.trim();
    let mut end = text.len();
    let mut sentences = 0;
    for (index, ch) in text.char_indices() {
        if matches!(ch, '.' | '!' | '?')
            && text[index + ch.len_utf8()..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace)
        {
            sentences += 1;
            if sentences == 2 {
                end = index + ch.len_utf8();
                break;
            }
        }
    }
    let mut end = end.min(280);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Why the decision may not be applied to `task`, at `current`, at all, if
/// it may not.
pub(super) fn refusal(
    task: &Task,
    current: &FinalRecoveryTaskRevision,
    request: &FinalRecoveryRequest,
) -> Option<String> {
    if task.status.is_terminal() {
        return Some(format!(
            "task is already {}; {TERMINAL_REFUSAL_MARK}",
            task.status
        ));
    }
    if current.changed_since(&request.observed) {
        return Some(format!(
            "task changed after the failure (was {} at {}, now {} at {}); the later decision \
             stands",
            request.observed.status,
            request.observed.updated_at.to_rfc3339(),
            current.status,
            current.updated_at.to_rfc3339()
        ));
    }
    None
}
