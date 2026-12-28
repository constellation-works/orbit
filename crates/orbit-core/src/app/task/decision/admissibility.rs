//! Read-time admissibility checks for open decision requests.
//!
//! Orbit never marks an answer as `recommended` when Orbit's own check refuses
//! it at that moment, and never recommends discarding a candidate while the
//! run can still be resumed. For a blocked run whose requeue lacks the
//! failure-handoff receipt keeping its pull request, this also attaches the
//! exact `orbit job resume` route (or reports that resumability could not be
//! checked without side effects instead of guessing).

use orbit_common::OrbitError;
use orbit_common::governance::task::task_id_alias_str;
use orbit_types::task::{
    DecisionAct, DecisionAction, DecisionAnswer, DecisionGate, DecisionRequest,
    DecisionRequestState, OrbitAct, PilotAdmissionVerdict, Task, TaskHistoryEntry, TaskStatus,
};
use serde_json::{Value, json};

use super::act::{checked_write_call, moved_bindings, operator_session};
use super::answering::{ensure_proposal_admissible, option_returns_blocked_task_to_backlog};
use super::backlog_return::refused_backlog_returns;
use crate::app::port::{TaskJob, TaskReview};
use crate::app::task;
use crate::app::task::pilot::{TaskPilotSubmitError, pilot_admission_hold};
use crate::app::task::requeue::job_resume_command;
use crate::app::task::{
    OwnerQuestionEvidence, RunResumableCheck, TaskDispatchPort, TaskPublicationPort, TaskReviewPort,
};
use crate::app::tool_call::ToolInvocationPort;
use crate::runtime::Run;

/// The refusal fragment emitted when a failed pipeline run has no
/// failure-handoff receipt keeping its pull request.
const MISSING_RECEIPT_PHRASE: &str =
    "the run's failure handoff recorded no receipt keeping its pull request";

/// Plain-language card text when a blocked run lacks a requeue receipt but can
/// still be resumed from its checkpoints.
const RESUME_INSTEAD_OF_DISCARD: &str = "The run can still be resumed with its change. To \
    continue with that change, press \"Run\" next to \"Resume\" on this task. Only if you want \
    to start over, press \"Discard and re-implement\" on this task.";

/// Plain-language card text when Orbit cannot check resumability without side
/// effects.
const RESUME_CHECK_UNAVAILABLE: &str = "Orbit could not check without side effects whether this \
    run can be resumed. Inspect the run before discarding its change.";

/// Recheck every open request on `task` without side effects:
/// - enrich a missing-receipt block-triage decision with the exact resume
///   command when the run can still be resumed (or note when the check was
///   unavailable without side effects),
/// - clear `recommended` whenever Orbit's own check refuses the recommended
///   answer right now, or when it would discard a candidate whose run can
///   still be resumed.
pub(super) fn recheck_open_decision_requests(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    requests: &mut [DecisionRequest],
) {
    let missing_receipt = missing_receipt_resume_check(rt, task, history);
    for request in requests
        .iter_mut()
        .filter(|request| request.state == DecisionRequestState::Open)
    {
        if request.gate == DecisionGate::BlockTriage
            && let Some((run_id, check)) = &missing_receipt
        {
            enrich_missing_receipt_decision(request, run_id, check);
        }
        if let Some(rec_id) = request.recommended.clone()
            && recommended_answer_refused(rt, task, history, request, &rec_id)
        {
            request.recommended = None;
        }
    }
}

/// Optional `resume_check` projection for `GET /api/decisions/{id}` /
/// `orbit decision show` on an open block-triage request whose run lacks a
/// failure-handoff receipt.
pub(super) fn decision_resume_check_json(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    request: &DecisionRequest,
) -> Option<Value> {
    if request.state != DecisionRequestState::Open || request.gate != DecisionGate::BlockTriage {
        return None;
    }
    let (run_id, check) = missing_receipt_resume_check(rt, task, history)?;
    match check {
        RunResumableCheck::Resumable => Some(json!({
            "state": "resumable",
            "run_id": run_id,
            "command": job_resume_command(&run_id),
        })),
        RunResumableCheck::Unavailable(reason) => Some(json!({
            "state": "unavailable",
            "run_id": run_id,
            "reason": reason,
        })),
        RunResumableCheck::NotResumable(_) => None,
    }
}

/// Whether `card` (an attached act card in shown JSON) indicates that Orbit
/// refuses this act right now.
pub(super) fn act_card_refused(card: &Value) -> bool {
    if card.pointer("/admission/allowed").and_then(Value::as_bool) == Some(false) {
        return true;
    }
    if card.get("unavailable").is_some_and(|v| !v.is_null()) {
        return true;
    }
    if card.get("bytes_changed").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    if card.get("at_head_matches").and_then(Value::as_bool) == Some(false) {
        return true;
    }
    if card.get("args").is_some_and(|v| !v.is_array()) {
        return true;
    }
    false
}

/// Whether `act` discards a task's candidate while that task's bound run can
/// still be resumed (or resumability could not be checked without side
/// effects).
pub(super) fn orbit_act_discards_resumable_candidate(rt: &Run, act: &OrbitAct) -> bool {
    let registry = rt.host().tool_registry();
    let Ok((operation, call)) = registry.resolve_tool_call(&act.tool, act.input.clone()) else {
        return false;
    };
    let discards = call
        .get("discard_candidate")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && matches!(
            operation.as_str(),
            "orbit.task.update" | "orbit.task.requeue" | "orbit.task.recover"
        );
    if !discards {
        return false;
    }
    let Some(task_id) = task_id_alias_str(&call) else {
        return false;
    };
    let Ok(target) = task::observe_task(rt.stored(), task_id) else {
        return false;
    };
    let Some(run_id) = target.job_run_id.as_deref() else {
        return false;
    };
    !matches!(
        TaskJob(rt).observe_run_resumable(run_id),
        RunResumableCheck::NotResumable(_)
    )
}

fn missing_receipt_resume_check(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
) -> Option<(String, RunResumableCheck)> {
    if task.status != TaskStatus::Blocked {
        return None;
    }
    let run_id = task.job_run_id.as_deref()?;
    if !task::requeue::run_published_through_pipeline(rt, task).unwrap_or(false) {
        return None;
    }
    let Err(error) = TaskJob(rt).check_escalated_publication_requeue_observed(task, history) else {
        return None;
    };
    let message = error.to_string();
    if !message.contains(MISSING_RECEIPT_PHRASE) && !message.contains("pr_checkpoint_missing") {
        return None;
    }
    Some((
        run_id.to_string(),
        TaskJob(rt).observe_run_resumable(run_id),
    ))
}

fn enrich_missing_receipt_decision(
    request: &mut DecisionRequest,
    run_id: &str,
    check: &RunResumableCheck,
) {
    let cmd = job_resume_command(run_id);
    match check {
        RunResumableCheck::Resumable => {
            let note = format!(
                "Run `{run_id}` lacks a failure-handoff receipt keeping its pull request so a \
                 requeue is refused, but it can still be resumed from its checkpoints with \
                 `{cmd}`."
            );
            prepend_operator_detail(request, &cmd, &note);
            if request.human_action.as_deref().is_some_and(|text| {
                text.contains("Discard and re-implement") && !text.contains("Resume")
            }) {
                request.human_action = Some(RESUME_INSTEAD_OF_DISCARD.to_string());
            }
        }
        RunResumableCheck::Unavailable(why) => {
            let note = format!(
                "Orbit could not check without side effects whether `{cmd}` can resume run \
                 `{run_id}` ({why}); inspect the run before discarding."
            );
            prepend_operator_detail(request, "without side effects", &note);
            if request.human_action.as_deref().is_some_and(|text| {
                text.contains("Discard and re-implement") && !text.contains("without side effects")
            }) {
                request.human_action = Some(RESUME_CHECK_UNAVAILABLE.to_string());
            }
        }
        RunResumableCheck::NotResumable(_) => {}
    }
}

fn prepend_operator_detail(request: &mut DecisionRequest, marker: &str, note: &str) {
    match request.operator_detail.as_deref() {
        Some(existing) if existing.contains(marker) => {}
        Some(existing) if !existing.trim().is_empty() => {
            request.operator_detail = Some(format!("{note}\n{existing}"));
        }
        _ => {
            request.operator_detail = Some(note.to_string());
        }
    }
}

fn recommended_answer_refused(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    request: &DecisionRequest,
    answer_id: &str,
) -> bool {
    let Some(answer) = request.answer(answer_id) else {
        return true;
    };
    match request.gate {
        DecisionGate::BlockTriage => block_triage_answer_refused(rt, task, history, answer),
        DecisionGate::ProposedApproval => proposed_approval_answer_refused(rt, task, answer),
        DecisionGate::PilotAdmission => pilot_admission_answer_refused(rt, task, answer_id),
        DecisionGate::AgentRequest => !rt.host().is_human_crew(task.crew.as_deref()),
        DecisionGate::ActRequest => {
            !rt.host().is_human_crew(task.crew.as_deref()) || act_answer_refused(rt, answer)
        }
        DecisionGate::ModelAnswerReview
        | DecisionGate::ConsensusDecision
        | DecisionGate::ConsensusCall => true,
        DecisionGate::ReviewApproval
        | DecisionGate::ResidentAuthority
        | DecisionGate::PluginRequest
        | DecisionGate::ScriptGrant => false,
    }
}

fn block_triage_answer_refused(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    answer: &DecisionAnswer,
) -> bool {
    if task.status != TaskStatus::Blocked {
        return true;
    }
    let Some(option) = answer.option.as_ref() else {
        return answer.id != "dismiss";
    };
    if matches!(option.action, Some(DecisionAction::RePilot))
        && matches!(
            TaskJob(rt).decision_pilot_preflight(&task.id),
            Err(TaskPilotSubmitError::Refused(_))
        )
    {
        return true;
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
    if option.action.is_none() && !rewrites {
        return true;
    }
    if !option_returns_blocked_task_to_backlog(&option.action) {
        return false;
    }
    let discards = rewrites
        && task::rewrite_strands_candidate_with(
            rt,
            task,
            Some(history),
            rewritten_desc,
            rewritten_criteria,
            true,
        )
        .unwrap_or(false);
    if discards {
        return task.job_run_id.as_deref().is_some_and(|run_id| {
            !matches!(
                TaskJob(rt).observe_run_resumable(run_id),
                RunResumableCheck::NotResumable(_)
            )
        });
    }
    if !rewrites
        && matches!(
            TaskReview(rt).owner_question_evidence(&task.id),
            Ok(OwnerQuestionEvidence::Pending)
        )
    {
        return false;
    }
    if matches!(TaskJob(rt).held_forge_observation_resume(task), Ok(Some(_))) {
        return true;
    }
    let mut preview = task.clone();
    if matches!(task::unsettled_run_with(rt, task, true), Ok(None)) {
        if let Some(desc) = rewritten_desc {
            preview.description = desc.to_string();
        }
        if let Some(criteria) = rewritten_criteria {
            preview.acceptance_criteria = criteria.to_vec();
        }
    }
    match task::authenticate_published_backlog_return_with(rt, &preview, Some(history), true) {
        Ok(_) => false,
        Err(
            OrbitError::InvalidInput(_)
            | OrbitError::SourceRepairRunStateRefused { .. }
            | OrbitError::JobValidation(_)
            | OrbitError::DecisionRefused { .. },
        ) => true,
        // Operational / forge outage errors are not refusals of the option.
        Err(_) => false,
    }
}

fn proposed_approval_answer_refused(rt: &Run, task: &Task, answer: &DecisionAnswer) -> bool {
    if task.status != TaskStatus::Proposed {
        return true;
    }
    if let Some(option) = answer.option.as_ref() {
        if matches!(option.action, Some(DecisionAction::Land)) {
            return true;
        }
        if matches!(option.action, Some(DecisionAction::RePilot))
            && matches!(
                TaskJob(rt).decision_pilot_preflight(&task.id),
                Err(TaskPilotSubmitError::Refused(_))
            )
        {
            return true;
        }
        let rewrites = option.rewrite.as_ref().is_some_and(|rewrite| {
            rewrite
                .description
                .as_deref()
                .is_some_and(|desc| desc.trim() != task.description.trim())
                || rewrite
                    .acceptance_criteria
                    .as_deref()
                    .is_some_and(|criteria| criteria != task.acceptance_criteria.as_slice())
        });
        if option.action.is_none() && !rewrites {
            return true;
        }
        let approves = matches!(
            option.action,
            Some(
                DecisionAction::Requeue
                    | DecisionAction::ChangeCrew { .. }
                    | DecisionAction::Split { .. }
            )
        );
        return approves
            && matches!(
                ensure_proposal_admissible(rt.host(), &task.id),
                Err(OrbitError::DecisionRefused { .. })
            );
    }
    match answer.id.as_str() {
        "approve" => matches!(
            ensure_proposal_admissible(rt.host(), &task.id),
            Err(OrbitError::DecisionRefused { .. })
        ),
        "reject" => false,
        _ => true,
    }
}

fn pilot_admission_answer_refused(rt: &Run, task: &Task, answer_id: &str) -> bool {
    let verdict = match answer_id {
        value if value == PilotAdmissionVerdict::ApproveAnyway.as_str() => {
            PilotAdmissionVerdict::ApproveAnyway
        }
        value if value == PilotAdmissionVerdict::Clear.as_str() => PilotAdmissionVerdict::Clear,
        value if value == PilotAdmissionVerdict::Evaluated.as_str() => {
            PilotAdmissionVerdict::Evaluated
        }
        _ => return true,
    };
    matches!(
        pilot_admission_hold(rt.host(), &task.id),
        Ok(Some(hold)) if !hold.accepts_decision_answer(verdict)
    )
}

fn act_answer_refused(rt: &Run, answer: &DecisionAnswer) -> bool {
    if matches!(moved_bindings(rt.stored(), &answer.acts), Ok(moved) if !moved.is_empty()) {
        return true;
    }
    if matches!(refused_backlog_returns(rt, &answer.acts), Ok(refused) if !refused.is_empty()) {
        return true;
    }
    let session = operator_session(rt.base());
    let jobs = TaskJob(rt);
    for act in &answer.acts {
        match act {
            DecisionAct::Orbit(orbit_act) => {
                if checked_write_call(rt.host(), &orbit_act.tool, &orbit_act.input).is_err() {
                    return true;
                }
                match rt.dry_run_tool(&orbit_act.tool, &orbit_act.input, session.clone()) {
                    Ok(found) if found.allowed && found.missing.is_empty() => {}
                    _ => return true,
                }
                if orbit_act_discards_resumable_candidate(rt, orbit_act) {
                    return true;
                }
            }
            DecisionAct::Script(script_act) => {
                if act_card_refused(&jobs.script_act_card(script_act)) {
                    return true;
                }
            }
            DecisionAct::FreeForm(free_form_act) => {
                if act_card_refused(&jobs.free_form_act_card(free_form_act)) {
                    return true;
                }
            }
        }
    }
    false
}
