//! One-click option answers: proposal admissibility, rewrites and re-pilot.

use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::task::{
    ACCEPT_FINDINGS_ANSWER_ID, DecisionAction, DecisionAnswer, DecisionGate, DecisionOption,
    DecisionRequest, ReadinessGap, ReadinessStage, TaskComment, TaskHistoryEntry, TaskRelation,
    TaskRelationType, TaskStatus, readiness_gaps,
};

use super::fresh::{DerivedAnswer, inputs_changed};
use super::record::AnswerAdmission;
use super::{CANDIDATE_DISCARDED_NOTE, DecisionAnswerEffects, decision_comment};
use crate::app::port::TaskJob;
use crate::app::port::TaskReview;
use crate::app::task;
use crate::app::task::TaskRecordUpdateParams;
use crate::app::task::decision::candidate_disposition::open_review_finding_lines;
use crate::app::task::decision::query::{DecisionInputs, local_task_decision_requests};
use crate::app::task::pilot;
use crate::app::task::pilot::STABLE_TIER_BREAKING_HOLD;
use crate::app::task::pilot::verified_no_diff;
use crate::app::task::pilot::{PilotAdmissionHold, TaskPilotSubmitError, pilot_assessable_status};
use crate::app::task::{
    OwnerQuestionEvidence, TaskDispatchPort, TaskPublicationPort, TaskRecords, TaskReviewPort,
};
use crate::app::task::{TaskAddParams, TaskUpdateParams};
use crate::runtime::Host;
use crate::runtime::Run;

/// What a block-triage option answer read from the forge and remote Git before
/// taking the task's write lock, together with the local inputs those reads
/// observed. Under the lock the answer admits these results only while the
/// local inputs are unchanged, so no forge or remote Git call runs under the
/// lock.
pub(super) struct OptionBacklogPreflight {
    inputs: DecisionInputs,
    discards: Result<bool, OrbitError>,
    preservation: Result<Option<TaskHistoryEntry>, OrbitError>,
}

/// Evaluate rewrite candidate-stranding and published backlog-return
/// authentication for a `BlockTriage` option answer before taking the task's
/// write lock. Returns `Ok(None)` when the answer is not a `BlockTriage`
/// option that touches a blocked task's candidate or backlog return. Errors
/// from the remote/authentication checks are stored inside the preflight so
/// under-lock request-state and caller refusals still take precedence.
pub(super) fn preflight_option_backlog_return(
    rt: &Run,
    task_id: &str,
    request_id: &str,
    answer_id: &str,
    derived: Option<&DerivedAnswer>,
) -> Result<Option<OptionBacklogPreflight>, OrbitError> {
    let local = local_task_decision_requests(rt, task_id)?;
    let inputs = local.inputs;
    let Some(request) = local
        .requests
        .into_iter()
        .find(|request| request.id == request_id)
    else {
        return Ok(None);
    };
    if request.state != orbit_types::task::DecisionRequestState::Open
        || request.gate != DecisionGate::BlockTriage
    {
        return Ok(None);
    }
    let answer = request
        .answers
        .iter()
        .find(|answer| answer.id == answer_id)
        .or_else(|| {
            derived
                .filter(|derived| derived.answer.id == answer_id)
                .map(|derived| &derived.answer)
        });
    let Some(option) = answer.and_then(|answer| answer.option.as_ref()) else {
        return Ok(None);
    };
    let task = task::get_task(rt.stored(), task_id)?;
    if task.status != TaskStatus::Blocked {
        return Ok(None);
    }
    let rewritten_desc = option
        .rewrite
        .as_ref()
        .and_then(|rewrite| rewrite.description.as_deref())
        .filter(|desc| desc.trim() != task.description.trim());
    let rewritten_criteria = option
        .rewrite
        .as_ref()
        .and_then(|rewrite| rewrite.acceptance_criteria.as_deref())
        .filter(|criteria| *criteria != task.acceptance_criteria.as_slice());
    let rewrites = rewritten_desc.is_some() || rewritten_criteria.is_some();
    let returns_to_backlog = option_returns_blocked_task_to_backlog(&option.action);
    if !rewrites && !returns_to_backlog {
        return Ok(None);
    }
    let discards = if rewrites {
        task::rewrite_strands_candidate(rt, &task, rewritten_desc, rewritten_criteria)
    } else {
        Ok(false)
    };
    let discards_now = matches!(discards, Ok(true));
    let evidence_pending = if !rewrites && returns_to_backlog {
        TaskReview(rt).owner_question_evidence(task_id)? == OwnerQuestionEvidence::Pending
    } else {
        false
    };
    let preservation = if discards.is_ok()
        && !discards_now
        && !evidence_pending
        && returns_to_backlog
        && TaskJob(rt).held_forge_observation_resume(&task)?.is_none()
    {
        let mut preview = task.clone();
        if task::unsettled_run(rt, &task)?.is_none() {
            if let Some(description) = rewritten_desc {
                preview.description = description.to_string();
            }
            if let Some(criteria) = rewritten_criteria {
                preview.acceptance_criteria = criteria.to_vec();
            }
        }
        task::authenticate_published_backlog_return(rt, &preview)
    } else {
        Ok(None)
    };
    Ok(Some(OptionBacklogPreflight {
        inputs,
        discards,
        preservation,
    }))
}

/// Apply a one-click option as the human: its rewrite, then its action,
/// then the move out of `blocked` (or the approval or re-pilot of a held
/// proposed task), with one comment naming the option and the note. The
/// caller holds the task's write lock and records the resolution (a
/// reject writes `resolution_history` with the status, and pull-request
/// closure is returned as deferred effects), so the whole answer closes
/// the request in one operation. Everything refusable is refused before
/// the first write, including a source-repair refusal of the backlog
/// return (evaluated ahead of the lock in `backlog_preflight`). A `split`
/// files its follow-up only after that authentication, so a refusal
/// applies nothing.
pub(super) fn apply_option_answer(
    rt: &Run,
    request: &DecisionRequest,
    answer: &DecisionAnswer,
    option: &DecisionOption,
    (note, actor_label, via): (Option<&str>, &str, &str),
    admission: AnswerAdmission,
) -> Result<DecisionAnswerEffects, OrbitError> {
    let AnswerAdmission {
        resolution_history,
        inputs,
        backlog_preflight,
        answers_reopening,
        ..
    } = admission;
    let inputs = &inputs;
    let task_id = request.task_id.as_str();
    let task = task::get_task(rt.stored(), task_id)?;
    let refuse = |reason: &str| {
        OrbitError::decision_refused(
            DecisionRefusalCode::AnswerNotApplicable,
            format!(
                "option `{}` cannot be applied ({reason}); nothing was applied and the request stays open",
                answer.id
            ),
        )
    };
    let blocked = request.gate == DecisionGate::BlockTriage;
    let expected = if blocked {
        TaskStatus::Blocked
    } else {
        TaskStatus::Proposed
    };
    if task.status != expected {
        return Err(refuse(&format!(
            "the task is {}, not {expected}",
            task.status
        )));
    }

    if matches!(option.action, Some(DecisionAction::RePilot)) {
        TaskJob(rt)
            .decision_pilot_preflight(task_id)
            .map_err(|error| match error {
                TaskPilotSubmitError::Refused(refusal) => refuse(&refusal.to_string()),
                TaskPilotSubmitError::Runtime(error) => error,
            })?;
    }
    let mut params = TaskUpdateParams::default();
    let mut applied = Vec::new();
    if let Some(rewrite) = &option.rewrite {
        if let Some(description) = &rewrite.description
            && description.trim() != task.description.trim()
        {
            params.description = Some(description.clone());
            applied.push("description rewritten");
        }
        if let Some(criteria) = &rewrite.acceptance_criteria
            && *criteria != task.acceptance_criteria
        {
            params.acceptance_criteria = Some(criteria.clone());
            applied.push("acceptance criteria rewritten");
        }
    }
    let rewrites = !applied.is_empty();
    let action_kind = option.action.as_ref().map(DecisionAction::kind);
    if option.action.is_none() && !rewrites {
        return Err(refuse("its rewrite leaves the task as it is"));
    }
    // A proposed task that the option approves must clear the same
    // screen an approval answer clears, before its rewrite lands.
    let approves = !blocked
        && matches!(
            option.action,
            Some(DecisionAction::Requeue | DecisionAction::ChangeCrew { .. })
                | Some(DecisionAction::Split { .. })
        );
    if approves {
        ensure_proposal_admissible(rt.host(), task_id)?;
    }

    // A rewrite that changes the specification a published or kept
    // candidate implements would be refused for that candidate; the
    // answer discards it with the rewrite instead, and says so.
    // Both candidate-stranding and backlog-return authentication were
    // evaluated ahead of this lock in `backlog_preflight` so no forge or
    // remote Git call runs under the lock.
    let needs_backlog_preflight =
        blocked && (rewrites || option_returns_blocked_task_to_backlog(&option.action));
    let preflight = if needs_backlog_preflight {
        let Some(preflight) = backlog_preflight.filter(|preflight| preflight.inputs == *inputs)
        else {
            return Err(inputs_changed(&request.id, task_id, &answer.id));
        };
        Some(preflight)
    } else {
        None
    };
    let (discards, preflight_preservation) = match preflight {
        Some(preflight) => (preflight.discards?, Some(preflight.preservation)),
        None => (false, None),
    };
    params.discard_candidate = discards;
    // [ORB-29978] A requeue that does not change the task still owes the
    // Linux host tests recorded beside the open owner question. The
    // answer is recorded; the task stays blocked until that evidence
    // arrives. When the evidence is already recorded, the answer also
    // leaves the task blocked so settlement can requeue it with
    // `review_evidence_received` once this answer is saved. A rewrite
    // changes the task meaning, so it returns to the backlog as before.
    let returns_to_backlog =
        blocked && !rewrites && option_returns_blocked_task_to_backlog(&option.action);
    let evidence = if returns_to_backlog {
        TaskReview(rt).owner_question_evidence(task_id)?
    } else {
        OwnerQuestionEvidence::Absent
    };
    let evidence_pending = evidence == OwnerQuestionEvidence::Pending;
    let evidence_resumes = evidence == OwnerQuestionEvidence::Ready;
    if answer.id == ACCEPT_FINDINGS_ANSWER_ID {
        if rewrites || !matches!(option.action, Some(DecisionAction::Requeue)) {
            return Err(refuse(
                "accepting an open finding only resumes the reviewed candidate",
            ));
        }
        let findings = open_review_finding_lines(rt.stored(), &task)?;
        if findings.is_empty() {
            return Err(refuse("no open review finding remains to accept"));
        }
        params.finding_acceptance = Some(format!(
            "accepted open review findings without changing the description or acceptance criteria: {}",
            findings.join("; ")
        ));
    }
    // Source repair of the backlog return is refused before a split
    // files its follow-up. `add_task` commits on its own, so a later
    // refusal of the parent update would leave the follow-up behind.
    // A rewrite that strands the candidate discards it and skips this
    // authentication, the same way the update does.
    let authenticated_backlog_preservation = if blocked
        && !discards
        && !evidence_pending
        && option_returns_blocked_task_to_backlog(&option.action)
    {
        // A run held on a read-only forge observation is not a requeue
        // source; its resume is the route that keeps the candidate.
        if let Some(run_id) = TaskJob(rt).held_forge_observation_resume(&task)? {
            return Err(refuse(&format!(
                "run `{run_id}` is held because completion could not read the forge \
                 (delivery_forge_observation_unavailable), and a requeue cannot adopt a held \
                 run's publication. Resume it with `orbit job resume {run_id}`: it reads the \
                 pull request again at its published head and readmits the task on the same \
                 candidate. To start over instead, discard explicitly with \
                 `orbit task requeue {task_id} --discard-candidate --reason \
                 '<why the candidate should be discarded>'`"
            )));
        }
        let preservation = match preflight_preservation {
            Some(result) => result?,
            None => return Err(inputs_changed(&request.id, task_id, &answer.id)),
        };
        Some(preservation)
    } else {
        None
    };

    let mut consequence = format!("Consequence: {}", answer.consequence);
    if !applied.is_empty() {
        consequence.push_str(&format!("\nApplied: {}.", applied.join(", ")));
    }
    if discards {
        consequence.push_str(CANDIDATE_DISCARDED_NOTE);
    }
    if let Some(kind) = action_kind {
        consequence.push_str(&format!("\nAction: {kind}."));
    }
    if evidence_pending {
        consequence.push_str(
            "\nHost evidence is still pending, so the task stays blocked until that evidence \
             is recorded.",
        );
    }
    if evidence_resumes {
        consequence.push_str(
            "\nHost evidence is already recorded, so the task returns to the backlog for a \
             fresh review.",
        );
    }
    let comment = decision_comment(
        request,
        &answer.id,
        &format!("option {} — {}", answer.id, option.summary),
        via,
        note,
        &consequence,
    );
    params.comment = Some(comment.clone());
    let actor = actor_label.to_string();
    let backlog = if blocked && !evidence_pending && !evidence_resumes {
        Some(TaskStatus::Backlog)
    } else {
        None
    };

    match &option.action {
        None | Some(DecisionAction::Requeue | DecisionAction::RePilot) => {
            params.status = backlog;
        }
        Some(DecisionAction::ChangeCrew { crew }) => {
            params.crew = Some(Some(crew.clone()));
            params.status = backlog;
        }
        Some(DecisionAction::Split {
            title,
            description,
            acceptance_criteria,
        }) => {
            let follow_up = task::add_task(
                rt,
                TaskAddParams {
                    title: title.clone(),
                    description: description.clone(),
                    acceptance_criteria: acceptance_criteria.clone(),
                    relations: vec![TaskRelation {
                        relation_type: TaskRelationType::SpawnedFrom,
                        target: task.id.clone(),
                        regression: None,
                    }],
                    comment: Some(format!(
                        "Filed by decision request {} on {} (option {}: {}).",
                        request.id, task.id, answer.id, option.summary
                    )),
                    context_files: task.context_files.clone(),
                    priority: task.priority,
                    status: Some(TaskStatus::Proposed),
                    ..TaskAddParams::default()
                },
            )?;
            params.comment = Some(format!(
                "{comment}\nFollow-up task filed: {} (proposed).",
                follow_up.id
            ));
            params.status = backlog;
        }
        Some(DecisionAction::Reject) => {
            let reason = note.map(str::to_string).unwrap_or_else(|| {
                format!(
                    "rejected via option {} of decision request {}",
                    answer.id, request.id
                )
            });
            let effects = task::reject_task_for_decision(
                rt.stored(),
                task_id,
                reason,
                Some(comment),
                blocked,
                answers_reopening,
                resolution_history,
            )?;
            return Ok(DecisionAnswerEffects {
                deferred_approval: Some(effects),
                ..Default::default()
            });
        }
        Some(DecisionAction::Land) => {
            return Err(refuse("landing requires the operator handoff route"));
        }
        Some(DecisionAction::Archive) => {
            params.status = Some(TaskStatus::Archived);
        }
    }
    let (_, update_effects) = task::update_task_as_human_deferring_effects(
        rt,
        task_id,
        params,
        actor,
        authenticated_backlog_preservation,
    )?;
    let explicit_pilot = matches!(option.action, Some(DecisionAction::RePilot));
    if explicit_pilot {
        TaskJob(rt).request_explicit_task_pilot(
            task_id,
            Some(actor_label),
            explicit_pilot_trigger(via),
            Default::default(),
        )
        .map_err(|error| OrbitError::Execution(format!(
            "The decision option's task edits were saved, but its pilot request failed and the \
             decision resolution was not recorded. Inspect the task and decision before \
             requesting another pilot: {error}"
        )))?;
    }
    let deferred_approval = if approves {
        let (_, effects) = task::approve_task_guarded_deferring_effects(
            rt,
            task_id,
            note.map(str::to_string),
            None,
        )?;
        Some(effects)
    } else {
        None
    };
    Ok(DecisionAnswerEffects {
        deferred_approval,
        deferred_update: Some(update_effects),
        requirements_rewritten: rewrites && !explicit_pilot,
        resume_owner_evidence: evidence_resumes,
        ..Default::default()
    })
}

fn explicit_pilot_trigger(via: &str) -> orbit_types::workflow::JobRunTrigger {
    match via {
        "dashboard" => orbit_types::workflow::JobRunTrigger::dashboard(),
        "mcp" => orbit_types::workflow::JobRunTrigger::mcp(),
        _ => orbit_types::workflow::JobRunTrigger::cli(),
    }
}

/// Under the answer's task lock, request the assessment of the edited
/// requirements. Record the answer first so a re-check sees the choice
/// in its inputs, and preserve it if job submission fails.
pub(super) fn request_pilot_after_decision_rewrite(
    rt: &Run,
    task_id: &str,
    actor_label: &str,
    via: &str,
) {
    let request_pilot = || -> Result<(), OrbitError> {
        let task = task::get_task(rt.stored(), task_id)?;
        if pilot_assessable_status(task.status)
            && !rt.host().is_human_crew(task.crew.as_deref())
            && matches!(
                pilot::pilot_admission_hold(rt.host(), task_id)?,
                Some(PilotAdmissionHold::StaleAssessment(_))
            )
        {
            TaskJob(rt)
                .request_explicit_task_pilot(
                    task_id,
                    Some(actor_label),
                    explicit_pilot_trigger(via),
                    Default::default(),
                )
                .map_err(|error| OrbitError::Execution(error.to_string()))?;
        }
        Ok(())
    };
    if let Err(error) = request_pilot() {
        let message = format!(
            "The decision answer was saved, but Orbit could not request a fresh pilot. {error}. An operator can run `orbit task repilot {task_id}` on the owner once the task is eligible."
        );
        if let Err(record_error) = rt.stored().stores().task_records().update(
            task_id,
            TaskRecordUpdateParams {
                actor: "system".into(),
                append_comments: vec![TaskComment {
                    actor: None,
                    at: chrono::Utc::now(),
                    by: "system".into(),
                    message: message.clone(),
                    operation_id: None,
                }],
                ..Default::default()
            },
        ) {
            tracing::warn!(
                task_id, %message, %record_error,
                "could not record the pilot submission failure"
            );
        }
    }
}

/// The task-pilot preparation and admission checks a digest-raised
/// proposal approval runs before promotion, unlike the advisory
/// screened approval an operator surface runs beside its warnings.
///
/// Refuses, before anything is written, while a pilot admission
/// hold or a `verified_no_diff` finding stands, or while a blocking
/// readiness gap stands at the proposed stage: no declared footprint
/// without the no-diff disposition, or an unassessed complexity.
/// The task stays proposed and the request stays open, so a later
/// answer can still land once the pilot prepares the task or a
/// verdict resolves the hold.
pub(in crate::app::task::decision) fn ensure_proposal_admissible(
    rt: &Host,
    task_id: &str,
) -> Result<(), OrbitError> {
    let task = task::get_task(rt.stored(), task_id)?;
    if task.status != TaskStatus::Proposed {
        // The approval path itself reports the wrong status.
        return Ok(());
    }
    if let Some(hold) = pilot::pilot_admission_hold(rt, task_id)? {
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::AnswerNotApplicable,
            format!(
                "task-pilot holds this proposal ({}) and an approval does not resolve that hold; nothing was applied, the task stays proposed and the request stays open",
                pilot_hold_classification(&hold)
            ),
        ));
    }
    if verified_no_diff(rt.stored(), task_id, task.status, &task.tags)?.is_some() {
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::AnswerNotApplicable,
            "task-pilot verified this proposal needs no change (pilot_verified_no_diff), so it is held for that disposition instead of promotion; nothing was applied, the task stays proposed and the request stays open",
        ));
    }
    let gaps: Vec<ReadinessGap> = readiness_gaps(
        ReadinessStage::Proposed,
        &task.tags,
        &task.context_files,
        task.complexity,
        orbit_types::task::TaskPilotState::Enabled,
    )
    .into_iter()
    .filter(ReadinessGap::is_blocking)
    .collect();
    if !gaps.is_empty() {
        let detail = gaps
            .iter()
            .map(|gap| format!("{} (fix: {})", gap.code.as_str(), gap.fix))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::AnswerNotApplicable,
            format!(
                "this proposal is not prepared for the backlog ({detail}); nothing was applied, the task stays proposed and the request stays open"
            ),
        ));
    }
    Ok(())
}

/// Whether a block-triage option returns the blocked task to `backlog`.
/// Reject, land and archive take another status and do not resume a
/// published candidate.
pub(crate) fn option_returns_blocked_task_to_backlog(action: &Option<DecisionAction>) -> bool {
    !matches!(
        action,
        Some(DecisionAction::Reject | DecisionAction::Land | DecisionAction::Archive)
    )
}

/// The hold classification a refusal names, in the vocabulary drain
/// approval and admission already report.
fn pilot_hold_classification(hold: &PilotAdmissionHold) -> &'static str {
    match hold {
        PilotAdmissionHold::StableTierBreaking(_) => STABLE_TIER_BREAKING_HOLD,
        PilotAdmissionHold::StaleAssessment(_) => "pilot_assessment_stale",
        PilotAdmissionHold::Duplicate => "pilot_duplicate",
        PilotAdmissionHold::AlreadyLanded => "pilot_already_landed",
        PilotAdmissionHold::OperatorValidation(_) => "operator_validation",
        PilotAdmissionHold::HostOperational(_) => "host_operational",
        PilotAdmissionHold::FootprintUnresolved(_) => "pilot_footprint_unresolved",
        PilotAdmissionHold::NativeOs(_) => "native_os",
    }
}
