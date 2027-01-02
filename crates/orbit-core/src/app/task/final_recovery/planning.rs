//! Decides what a final-recovery decision does to its task: the planned write
//! each decision resolves to, and the guards that refuse a decision or a
//! requeue it may not take.

use orbit_common::OrbitError;
use orbit_types::task::{
    FINAL_RECOVERY_COMPLETED_EVENT, Task, TaskStatus, decision_option_answers,
};
use orbit_types::workflow::{FinalRecoveryAct, FinalRecoveryDecision, TransientInfraBlock};

use super::FINAL_RECOVERY_REQUEUED_EVENT;
use super::mechanical::{FrictionRef, plan_friction_reported, plan_rerun_ci, plan_resume_run};
use super::plan::{ARCHIVED_EVENT, Plan, REJECTED_EVENT, RaisedDecision, comment_header};
use super::publication::unresumable_publication;
use super::request::{
    FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest, TERMINAL_REFUSAL_MARK,
};
use super::requeue_count::recent_requeues;
use super::revision::FinalRecoveryTaskRevision;
use super::verify::verify_on_base;
use crate::app::port::TaskJob;
use crate::app::task::{self, PipelineWaitPublication, TaskPublicationPort};
use crate::runtime::Run;

/// Built-in expiry (in hours) for a final-recovery requeue wait condition.
const FINAL_RECOVERY_WAIT_HOURS: u32 = 24;

pub(super) fn plan(
    rt: &Run,
    task: &Task,
    request: &FinalRecoveryRequest,
    decision: &FinalRecoveryDecision,
    infra: Option<&TransientInfraBlock>,
    interrupted_publication: bool,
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
            rt.base().env(),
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
                Plan::escalated_with_decision(
                    request,
                    &header,
                    &reason,
                    &format!(
                        "evidence_commit: {}\nrationale: {}",
                        evidence_commit.trim(),
                        rationale.trim()
                    ),
                    Some(reason.clone()),
                    RaisedDecision::asking_action(
                        "Orbit thinks this work is on the base branch already, but the \
                         commit it named does not show that.",
                        Some(FinalRecoveryAct::Reversible),
                        "Check whether the work is there. If it is, close the task; if not, send \
                         it back for another run.",
                    )
                    .with_finding(&reason)
                    .with_route(format!(
                        "Find the commit that delivers this task on '{}', or move the task by \
                         hand.",
                        request.base_ref
                    )),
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
        FinalRecoveryDecision::Requeue { reason, after } => {
            let bound = request.requeue_bound;
            let recent = recent_requeues(rt.stored(), &task.id, bound.window)?;
            if recent >= bound.max_requeues {
                let limit = format!(
                    "requeue refused: final recovery already requeued this task {recent} \
                     time(s) in the last {} hour(s) (limit {})",
                    bound.window.num_hours(),
                    bound.max_requeues
                );
                let history = task::get_task_history(rt.stored(), &task.id)?;
                let mut waits = super::wait::wait_history(&history);
                let reason = match after {
                    Some(after) => format!("Latest requested wait: {after}. {}", reason.trim()),
                    None => format!("Requeue reason: {}", reason.trim()),
                };
                if after.is_some() {
                    waits.push(reason.clone());
                }
                let summary = format!(
                    "Orbit has already sent this task back {recent} times in {} hours, and it \
                     stopped again.",
                    bound.window.num_hours()
                );
                let raise = if waits.is_empty() {
                    RaisedDecision::asking_action(
                        &summary,
                        Some(FinalRecoveryAct::Reversible),
                        "Look at why it keeps stopping, then decide whether it should be tried \
                         again.",
                    )
                } else {
                    let publication = TaskJob(rt).pipeline_wait_publication(task)?;
                    let resumable =
                        matches!(publication, Some(PipelineWaitPublication::Unresumable(_))).then(
                            || {
                                let run_id = task.job_run_id.as_deref().unwrap_or(&request.run_id);
                                (
                                    run_id,
                                    TaskJob(rt).observe_run_resumable_for_final_recovery(run_id),
                                )
                            },
                        );
                    RaisedDecision::review_wait_decision(
                        publication,
                        resumable,
                        &summary,
                        waits,
                        task,
                    )
                }
                .with_finding(&limit);
                Plan::escalated_with_decision(
                    request,
                    &header,
                    &limit,
                    &reason,
                    Some(limit.clone()),
                    raise,
                )
            } else if let Some(reason) = after
                .as_ref()
                .and_then(|after| super::wait::refusal(task, after))
            {
                Plan::escalated_with_decision(
                    request,
                    &header,
                    &reason,
                    "",
                    Some(reason.clone()),
                    RaisedDecision::asking_action(
                        "Orbit wanted this task to wait for another one, but this task \
                         does not depend on it.",
                        Some(FinalRecoveryAct::Reversible),
                        "Decide whether this task can be tried again now.",
                    )
                    .with_finding(&reason),
                )
            } else if let Some(plan) = unresumable_publication(
                rt,
                task,
                request,
                &header,
                "requeue",
                interrupted_publication,
            )? {
                plan
            } else {
                let mut plan = Plan {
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
                };
                if let Some(after) = after {
                    super::wait::record(
                        request,
                        rt.base().workspace_base_branch(),
                        FINAL_RECOVERY_WAIT_HOURS,
                        after,
                        reason,
                        &mut plan,
                    )?;
                }
                plan
            }
        }
        FinalRecoveryDecision::ResumeRun { run_id, reason } => {
            plan_resume_run(rt, task, request, &header, run_id.trim(), reason)
        }
        FinalRecoveryDecision::RerunCi { head_sha, reason } => plan_rerun_ci(
            rt,
            task,
            request,
            &header,
            head_sha.trim(),
            reason,
            interrupted_publication,
        ),
        FinalRecoveryDecision::FrictionReported {
            friction_id,
            friction_title,
            friction_body,
            human_action,
            summary,
            act,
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
                rt.host(),
                task,
                request,
                &header,
                friction,
                (*act, human_action),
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
                    finding: None,
                    route: None,
                    act: None,
                    wait_history: Vec::new(),
                },
            )
        }
        FinalRecoveryDecision::Escalate {
            diagnosis,
            human_action,
            summary,
            act,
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
            None => Plan::escalated_with_decision(
                request,
                &header,
                diagnosis.trim(),
                "",
                None,
                RaisedDecision::asking_action(
                    summary
                        .as_deref()
                        .unwrap_or_else(|| first_sentences(diagnosis)),
                    *act,
                    human_action,
                )
                .with_finding(diagnosis),
            ),
        },
    })
}

/// The opening of `text` for a card: its first two sentences, at most 280
/// characters.
pub(in crate::app::task) fn first_sentences(text: &str) -> &str {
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
