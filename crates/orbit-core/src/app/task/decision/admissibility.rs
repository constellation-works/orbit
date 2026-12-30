//! Read-time admissibility checks for open decision requests.
//!
//! Orbit never marks an answer as `recommended` when Orbit's own check refuses
//! it at that moment, and never recommends discarding a candidate while the
//! run can still be resumed. For a blocked run whose requeue lacks the
//! failure-handoff receipt keeping its pull request, this also attaches the
//! exact `orbit job resume` route (or reports that resumability could not be
//! checked without side effects instead of guessing).
//!
//! The same check says where a recommendation comes from. It tells a refusal
//! from a check that could not be made, so only an answer Orbit recommends and
//! has just checked reads as checked. `recommended` itself is cleared on a
//! refusal alone: who may answer a request reads it.

use orbit_common::governance::task::task_id_alias_str;
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::task::{
    DecisionAct, DecisionAction, DecisionAnswer, DecisionGate, DecisionRecommendation,
    DecisionRecommendationSource, DecisionRequest, DecisionRequestState, ORBIT_REQUEST_MECHANISM,
    OrbitAct, PilotAdmissionVerdict, Task, TaskHistoryEntry, TaskStatus,
};
use serde_json::{Value, json};

use super::act::{checked_write_call, moved_bindings, operator_session};
use super::answering::{ensure_proposal_admissible, option_returns_blocked_task_to_backlog};
use super::backlog_return::refused_backlog_returns;
use super::wording::shown_answer;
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

/// The answer that keeps a task waiting and changes nothing.
const WAIT_ANSWER_ID: &str = "dismiss";

/// Plain-language card text when a blocked run lacks a requeue receipt but can
/// still be resumed from its checkpoints.
const RESUME_INSTEAD_OF_DISCARD: &str = "The run can still be resumed with its change. To \
    continue with that change, press \"Run\" next to \"Resume\" on this task. Only if you want \
    to start over, press \"Discard and re-implement\" on this task.";

/// Plain-language card text when Orbit cannot check resumability without side
/// effects.
const RESUME_CHECK_UNAVAILABLE: &str = "Orbit could not check without side effects whether this \
    run can be resumed. Inspect the run before discarding its change.";

/// What Orbit's own check of one answer found.
pub(super) enum AnswerCheck {
    /// Orbit would take the answer now.
    Accepted,
    /// Orbit would refuse the answer now. The answer itself says why.
    Refused,
    /// Orbit would refuse a published block-triage requeue only because the
    /// candidate's required checks failed/have not finished or its pull request
    /// conflicts with its base — the exact stop resident source repair fixes.
    RefusedByChecksOrConflict,
    /// A read the check needs failed, so it says nothing about the answer.
    NotChecked,
}

impl AnswerCheck {
    fn refused_if(refused: bool) -> Self {
        if refused {
            Self::Refused
        } else {
            Self::Accepted
        }
    }

    /// An acceptance that rests on a read that failed is no check.
    fn unless_unread(self, unread: bool) -> Self {
        match self {
            Self::Accepted if unread => Self::NotChecked,
            other => other,
        }
    }
}

/// What checking every answer but the advised wait found.
enum OtherAnswers<'a> {
    /// Orbit would take this one now.
    Accepted(&'a DecisionAnswer),
    Refused,
    NotChecked,
}

/// Recheck every open request on `task` without side effects:
/// - enrich a missing-receipt block-triage decision with the exact resume
///   command when the run can still be resumed (or note when the check was
///   unavailable without side effects),
/// - clear `recommended` whenever Orbit's own check refuses the recommended
///   answer right now, or when it would discard a candidate whose run can
///   still be resumed. When `keep_checks_or_conflict_recommendation` is true
///   (resident delivery-recovery admission), a published block-triage requeue
///   refused solely for red/pending checks or a conflicting pull request keeps
///   its recommendation so source repair can proceed.
pub(super) fn recheck_open_decision_requests_with(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    requests: &mut [DecisionRequest],
    keep_checks_or_conflict_recommendation: bool,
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
        if let Some(rec_id) = request.recommended.clone() {
            let check = check_answer(rt, task, history, request, &rec_id);
            match check {
                AnswerCheck::Refused => {
                    request.recommended = None;
                }
                AnswerCheck::RefusedByChecksOrConflict => {
                    if !keep_checks_or_conflict_recommendation {
                        request.recommended = None;
                    }
                }
                AnswerCheck::Accepted | AnswerCheck::NotChecked => {
                    request.marks.recommendation = recommendation(request, &rec_id, &check);
                }
            }
        }
    }
}

/// Mark whether each open answer can be undone, keeping a mark an earlier step
/// made from better evidence. `has_finished_change` says whether the task holds
/// a finished change that rejecting it gives up; it is read at most once, and
/// only for a request that offers a rejection.
pub(super) fn mark_undo(
    requests: &mut [DecisionRequest],
    has_finished_change: &dyn Fn() -> Option<bool>,
) {
    let mut finished_change = None;
    for request in requests
        .iter_mut()
        .filter(|request| request.state == DecisionRequestState::Open)
    {
        let answers: Vec<(String, bool)> = request
            .answers
            .iter()
            .filter(|answer| !request.marks.undo.contains_key(&answer.id))
            .map(|answer| {
                let rejects = request.gate == DecisionGate::BlockTriage
                    && answer
                        .option
                        .as_ref()
                        .is_some_and(|option| option.action == Some(DecisionAction::Reject));
                (answer.id.clone(), rejects)
            })
            .collect();
        for (answer, rejects) in answers {
            let loses_change = rejects
                .then(|| *finished_change.get_or_insert_with(has_finished_change))
                .flatten();
            request.mark_undo(&answer, loses_change);
        }
    }
}

/// The recommendations of requests read from local records alone: nothing was
/// checked, so none reads as checked.
pub(super) fn mark_unchecked_recommendations(requests: &mut [DecisionRequest]) {
    for request in requests
        .iter_mut()
        .filter(|request| request.state == DecisionRequestState::Open)
    {
        request.marks.recommendation = request
            .recommended
            .clone()
            .filter(|answer| may_be_recommended(request, answer))
            .map(|answer| unchecked(request, answer));
    }
}

/// Whether the recommended `answer_id` is one of the built-in answers
/// Orbit checks itself: final recovery and the pilot-warning triage name
/// their own answers `done` and `dismiss`, and number the options an agent
/// proposed instead.
fn recommended_by_orbit(request: &DecisionRequest, answer_id: &str) -> bool {
    matches!(
        request.raised_by.as_str(),
        "final_recovery" | "pilot_warning_triage"
    ) && matches!(answer_id, "done" | "dismiss")
}

/// Whether Orbit's own code wrote the recommendation: a built-in answer
/// above, or any answer of a request raised through the trusted
/// `orbit_request` mechanism core sets on its internal raises. The filer
/// is a label the caller names itself, so provenance never reads it: an
/// agent raise that borrows an internal filer name is still an agent's.
fn orbit_authored(request: &DecisionRequest, answer_id: &str) -> bool {
    request.raised_by == ORBIT_REQUEST_MECHANISM || recommended_by_orbit(request, answer_id)
}

/// A merge is the operator's to judge, so approving a review or landing a
/// pull request is never recommended, whoever marked it.
fn may_be_recommended(request: &DecisionRequest, answer_id: &str) -> bool {
    request.gate != DecisionGate::ReviewApproval
        && request.answer(answer_id).is_some_and(|answer| {
            !answer
                .option
                .as_ref()
                .is_some_and(|option| option.action == Some(DecisionAction::Land))
        })
}

/// The recommendation when nothing was checked. The reason follows from the
/// request alone, so every read of it gives the same one.
fn unchecked(request: &DecisionRequest, answer: String) -> DecisionRecommendation {
    // A request recorded before categories does not say who recommended it.
    let known = request.category.is_some();
    let (source, reason) = if known && !orbit_authored(request, &answer) {
        (
            DecisionRecommendationSource::AgentOpinion,
            "This is the opinion of the agent that asked.",
        )
    } else {
        (
            DecisionRecommendationSource::NotChecked,
            if known && answer == "dismiss" {
                "Orbit checks this when you open the request."
            } else if known && request.human_action.is_some() {
                "Orbit cannot see whether the action was taken."
            } else {
                "Orbit could not check this now."
            },
        )
    };
    DecisionRecommendation {
        answer,
        source,
        reason: reason.to_string(),
        checked_at: None,
    }
}

/// Where the recommendation of `answer_id`, which `check` did not refuse,
/// comes from; `None` when the request should show none. Waiting is left
/// unchecked: see [`check_waiting_recommendation`].
fn recommendation(
    request: &DecisionRequest,
    answer_id: &str,
    check: &AnswerCheck,
) -> Option<DecisionRecommendation> {
    if !may_be_recommended(request, answer_id) {
        return None;
    }
    let mut found = unchecked(request, answer_id.to_string());
    // Provenance alone never checks a recommendation: only the built-in
    // answers this check judges upgrade, so an internally raised pick
    // stays not_checked even when its gate's answer would be taken.
    if found.source == DecisionRecommendationSource::NotChecked
        && recommended_by_orbit(request, answer_id)
        && request.category.is_some()
        && answer_id != "dismiss"
        && request.human_action.is_none()
        && matches!(check, AnswerCheck::Accepted)
    {
        mark_checked(
            &mut found,
            "It is still stopped, and nothing keeps it from being tried again.",
        );
    }
    Some(found)
}

fn mark_checked(found: &mut DecisionRecommendation, reason: &str) {
    found.source = DecisionRecommendationSource::OrbitChecked;
    found.reason = reason.to_string();
    found.checked_at = Some(chrono::Utc::now());
}

/// Check Orbit's own advice to wait, which is right only while no other answer
/// can go through. Each other answer that returns the task to the backlog can
/// read the forge, so only the read of one request makes this check: a list
/// never waits for it. The first read that fails ends the check.
///
/// The request and the advised answer are confirmed on the same `task` and
/// `history` the other answers are judged against: they can be newer than the
/// read `request` came from, and every answer of a task that has left that
/// block is refused.
pub(super) fn check_waiting_recommendation(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    request: &mut DecisionRequest,
) {
    if !waiting_is_advised(request) {
        return;
    }
    let still_applies =
        orbit_types::task::decision_requests_from_history(task, history, None, chrono::Utc::now())
            .iter()
            .any(|now| now.id == request.id && now.state == DecisionRequestState::Open)
            && matches!(
                check_answer(rt, task, history, request, WAIT_ANSWER_ID),
                AnswerCheck::Accepted
            );
    if !still_applies {
        request.marks.recommendation = None;
        return;
    }
    match check_other_answers(rt, task, history, request) {
        OtherAnswers::Accepted(_) => request.marks.recommendation = None,
        OtherAnswers::Refused => {
            if let Some(found) = request.marks.recommendation.as_mut() {
                mark_checked(
                    found,
                    "No other answer can go through now, and this one changes nothing.",
                );
            }
        }
        OtherAnswers::NotChecked => {
            if let Some(found) = request.marks.recommendation.as_mut() {
                found.reason = "Orbit could not check this now.".to_string();
            }
        }
    }
}

/// Refuse a press of Orbit's advice to wait once another answer can go
/// through: recording it would close the request on advice that no longer
/// holds. `request` is the local read that located the request, and
/// `answer_id` the answer pressed. Call it with no task lock held, because the
/// check can read the forge, and raise its refusal only once the locked
/// admission has accepted the request and the caller. A check that cannot be
/// made refuses nothing, and a request that no longer applies is left to the
/// locked admission.
pub(super) fn ensure_waiting_advice_holds(
    rt: &Run,
    request: &DecisionRequest,
    answer_id: &str,
) -> Result<(), OrbitError> {
    if answer_id != WAIT_ANSWER_ID
        || request.gate != DecisionGate::BlockTriage
        || request.state != DecisionRequestState::Open
        || !waiting_is_advised(request)
    {
        return Ok(());
    }
    let task = task::observe_task(rt.stored(), &request.task_id)?;
    if task.status != TaskStatus::Blocked {
        return Ok(());
    }
    let history = task::get_task_history(rt.stored(), &request.task_id)?;
    let OtherAnswers::Accepted(other) = check_other_answers(rt, &task, &history, request) else {
        return Ok(());
    };
    let (label, _) = shown_answer(request, other);
    Err(OrbitError::decision_refused(
        DecisionRefusalCode::AnswerNotApplicable,
        format!(
            "keeping task {} blocked is no longer recommended, because `{}` (answer `{}`) can \
             go through now; nothing was applied and the request stays open. Refresh the \
             decision and choose that answer, or leave the request open to keep the task blocked",
            task.id, label, other.id
        ),
    ))
}

/// Whether `request` carries Orbit's own advice to wait, not yet checked.
fn waiting_is_advised(request: &DecisionRequest) -> bool {
    request.category.is_some()
        && recommended_by_orbit(request, WAIT_ANSWER_ID)
        && request.marks.recommendation.as_ref().is_some_and(|found| {
            found.answer == WAIT_ANSWER_ID
                && found.source == DecisionRecommendationSource::NotChecked
        })
}

fn check_other_answers<'a>(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    request: &'a DecisionRequest,
) -> OtherAnswers<'a> {
    for other in request
        .answers
        .iter()
        .filter(|other| other.id != WAIT_ANSWER_ID)
    {
        match check_answer(rt, task, history, request, &other.id) {
            AnswerCheck::Refused | AnswerCheck::RefusedByChecksOrConflict => {}
            AnswerCheck::Accepted => return OtherAnswers::Accepted(other),
            AnswerCheck::NotChecked => return OtherAnswers::NotChecked,
        }
    }
    OtherAnswers::Refused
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

/// Why `card` (an attached act card in shown JSON) says that Orbit refuses
/// this act right now, or `None`.
fn act_card_refusal(card: &Value) -> Option<String> {
    if card.pointer("/admission/allowed").and_then(Value::as_bool) == Some(false) {
        let denial = card.pointer("/admission/denial").and_then(Value::as_str);
        return Some(denial.unwrap_or("the call is not allowed").to_string());
    }
    if let Some(unavailable) = card.get("unavailable").filter(|value| !value.is_null()) {
        let message = unavailable.get("message").and_then(Value::as_str);
        return Some(message.unwrap_or("it is not available").to_string());
    }
    if card.get("bytes_changed").and_then(Value::as_bool) == Some(true) {
        return Some("the script changed since it was asked".to_string());
    }
    if card.get("at_head_matches").and_then(Value::as_bool) == Some(false) {
        return Some("the checkout moved to another commit".to_string());
    }
    if card.get("args").is_some_and(|args| !args.is_array()) {
        return Some("its arguments cannot be read".to_string());
    }
    None
}

/// Whether `card` says that Orbit refuses this act right now.
pub(super) fn act_card_refused(card: &Value) -> bool {
    act_card_refusal(card).is_some()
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

fn check_answer(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    request: &DecisionRequest,
    answer_id: &str,
) -> AnswerCheck {
    let Some(answer) = request.answer(answer_id) else {
        return AnswerCheck::Refused;
    };
    let not_held_by_a_person =
        || AnswerCheck::refused_if(!rt.host().is_human_crew(task.crew.as_deref()));
    match request.gate {
        DecisionGate::BlockTriage => check_block_triage_answer(rt, task, history, answer),
        DecisionGate::ProposedApproval => check_proposed_approval_answer(rt, task, request, answer),
        DecisionGate::PilotAdmission => check_pilot_admission_answer(rt, task, answer_id),
        DecisionGate::AgentRequest => not_held_by_a_person(),
        DecisionGate::ActRequest => match not_held_by_a_person() {
            AnswerCheck::Accepted => check_acts(rt, answer),
            refused => refused,
        },
        DecisionGate::ModelAnswerReview
        | DecisionGate::ConsensusDecision
        | DecisionGate::ConsensusCall => AnswerCheck::Refused,
        DecisionGate::ReviewApproval
        | DecisionGate::ResidentAuthority
        | DecisionGate::PluginRequest
        | DecisionGate::ScriptGrant => AnswerCheck::NotChecked,
    }
}

/// The task-pilot preflight of a re-pilot option: its refusal, or whether it
/// could not be read.
fn check_pilot_preflight(rt: &Run, task: &Task) -> AnswerCheck {
    match TaskJob(rt).decision_pilot_preflight(&task.id) {
        Ok(()) => AnswerCheck::Accepted,
        Err(TaskPilotSubmitError::Refused(_)) => AnswerCheck::Refused,
        Err(TaskPilotSubmitError::Runtime(_)) => AnswerCheck::NotChecked,
    }
}

fn check_block_triage_answer(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    answer: &DecisionAnswer,
) -> AnswerCheck {
    if task.status != TaskStatus::Blocked {
        return AnswerCheck::Refused;
    }
    let Some(option) = answer.option.as_ref() else {
        return AnswerCheck::refused_if(answer.id != "dismiss");
    };
    let mut unread = false;
    if matches!(option.action, Some(DecisionAction::RePilot)) {
        match check_pilot_preflight(rt, task) {
            AnswerCheck::Accepted => {}
            AnswerCheck::NotChecked => unread = true,
            refusal => return refusal,
        }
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
        return AnswerCheck::Refused;
    }
    if !option_returns_blocked_task_to_backlog(&option.action) {
        return AnswerCheck::Accepted.unless_unread(unread);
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
        .unwrap_or_else(|_| {
            unread = true;
            false
        });
    if discards {
        return AnswerCheck::refused_if(task.job_run_id.as_deref().is_some_and(|run_id| {
            !matches!(
                TaskJob(rt).observe_run_resumable(run_id),
                RunResumableCheck::NotResumable(_)
            )
        }))
        .unless_unread(unread);
    }
    if !rewrites {
        match TaskReview(rt).owner_question_evidence(&task.id) {
            Ok(OwnerQuestionEvidence::Pending) => {
                return AnswerCheck::Accepted.unless_unread(unread);
            }
            Ok(_) => {}
            Err(_) => unread = true,
        }
    }
    match TaskJob(rt).held_forge_observation_resume(task) {
        Ok(Some(_)) => return AnswerCheck::Refused,
        Ok(None) => {}
        Err(_) => unread = true,
    }
    let mut preview = task.clone();
    match task::unsettled_run_with(rt, task, true) {
        Ok(None) => {
            if let Some(desc) = rewritten_desc {
                preview.description = desc.to_string();
            }
            if let Some(criteria) = rewritten_criteria {
                preview.acceptance_criteria = criteria.to_vec();
            }
        }
        Ok(Some(_)) => {}
        Err(_) => unread = true,
    }
    match task::authenticate_published_backlog_return_with(rt, &preview, Some(history), true) {
        Ok(_) => AnswerCheck::Accepted.unless_unread(unread),
        Err(ref error)
            if !rewrites
                && matches!(option.action, Some(DecisionAction::Requeue))
                && is_checks_or_conflict_requeue_refusal(error) =>
        {
            AnswerCheck::RefusedByChecksOrConflict
        }
        Err(
            OrbitError::InvalidInput(_)
            | OrbitError::SourceRepairRunStateRefused { .. }
            | OrbitError::JobValidation(_)
            | OrbitError::DecisionRefused { .. },
        ) => AnswerCheck::Refused,
        // Operational / forge outage errors are not refusals of the option.
        Err(_) => AnswerCheck::NotChecked,
    }
}

/// Whether `error` is a refusal from `require_green_required_checks` solely
/// because required checks failed, have not finished/reported, or the pull
/// request conflicts with its base — stops that source repair resolves.
fn is_checks_or_conflict_requeue_refusal(error: &OrbitError) -> bool {
    let message = match error {
        OrbitError::InvalidInput(msg) | OrbitError::JobValidation(msg) => msg.as_str(),
        _ => return false,
    };
    message.contains("conflicts with its base")
        || message.contains("required checks failed on the recorded head:")
        || message.contains("required checks have not finished on the recorded head:")
        || message.contains("the recorded head reports no required check, so none has passed")
        || message.contains("required checks have not reported on the recorded head:")
}

fn check_proposal_admissible(rt: &Run, task: &Task) -> AnswerCheck {
    match ensure_proposal_admissible(rt.host(), &task.id) {
        Ok(()) => AnswerCheck::Accepted,
        Err(OrbitError::DecisionRefused { .. }) => AnswerCheck::Refused,
        Err(_) => AnswerCheck::NotChecked,
    }
}

fn check_proposed_approval_answer(
    rt: &Run,
    task: &Task,
    request: &DecisionRequest,
    answer: &DecisionAnswer,
) -> AnswerCheck {
    if task.status != TaskStatus::Proposed {
        return AnswerCheck::Refused;
    }
    if let Some(option) = answer.option.as_ref() {
        if matches!(option.action, Some(DecisionAction::Land)) {
            return AnswerCheck::Refused;
        }
        let mut unread = false;
        if matches!(option.action, Some(DecisionAction::RePilot)) {
            match check_pilot_preflight(rt, task) {
                AnswerCheck::Accepted => {}
                AnswerCheck::NotChecked => unread = true,
                refusal => return refusal,
            }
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
            return AnswerCheck::Refused;
        }
        let approves = matches!(
            option.action,
            Some(
                DecisionAction::Requeue
                    | DecisionAction::ChangeCrew { .. }
                    | DecisionAction::Split { .. }
            )
        );
        return if approves {
            match task::warning_approval::binding(rt.stored(), request, &answer.id) {
                Ok(Some(binding)) => match binding.resolve(
                    rt.host(),
                    request,
                    "human",
                    "Checking whether this approval can be offered.",
                ) {
                    Ok(_) => AnswerCheck::Accepted,
                    Err(OrbitError::DecisionRefused { .. }) => AnswerCheck::Refused,
                    Err(_) => AnswerCheck::NotChecked,
                },
                Ok(None) => check_proposal_admissible(rt, task),
                Err(OrbitError::DecisionRefused { .. }) => AnswerCheck::Refused,
                Err(_) => AnswerCheck::NotChecked,
            }
        } else {
            AnswerCheck::Accepted
        }
        .unless_unread(unread);
    }
    match answer.id.as_str() {
        "approve" => check_proposal_admissible(rt, task),
        "reject" => AnswerCheck::Accepted,
        _ => AnswerCheck::Refused,
    }
}

fn check_pilot_admission_answer(rt: &Run, task: &Task, answer_id: &str) -> AnswerCheck {
    let verdict = match answer_id {
        value if value == PilotAdmissionVerdict::ApproveAnyway.as_str() => {
            PilotAdmissionVerdict::ApproveAnyway
        }
        value if value == PilotAdmissionVerdict::Clear.as_str() => PilotAdmissionVerdict::Clear,
        value if value == PilotAdmissionVerdict::Evaluated.as_str() => {
            PilotAdmissionVerdict::Evaluated
        }
        _ => {
            return AnswerCheck::Refused;
        }
    };
    match pilot_admission_hold(rt.host(), &task.id) {
        Ok(hold) => {
            AnswerCheck::refused_if(hold.is_some_and(|hold| !hold.accepts_decision_answer(verdict)))
        }
        Err(_) => AnswerCheck::NotChecked,
    }
}

fn check_acts(rt: &Run, answer: &DecisionAnswer) -> AnswerCheck {
    let mut unread = false;
    for found in [
        moved_bindings(rt.stored(), &answer.acts),
        refused_backlog_returns(rt, &answer.acts),
    ] {
        match found {
            Ok(refusals) if refusals.is_empty() => {}
            Ok(_) => return AnswerCheck::Refused,
            Err(_) => unread = true,
        }
    }
    if !unmakeable_acts(rt, &answer.acts).is_empty() {
        return AnswerCheck::Refused;
    }
    let discards = answer.acts.iter().any(|act| {
        matches!(act, DecisionAct::Orbit(act) if orbit_act_discards_resumable_candidate(rt, act))
    });
    AnswerCheck::refused_if(discards).unless_unread(unread)
}

/// The calls among `acts` that this host cannot make as written now, each
/// with the reason. Makes no call.
pub(super) fn unmakeable_acts(rt: &Run, acts: &[DecisionAct]) -> Vec<String> {
    let session = operator_session(rt.base());
    let jobs = TaskJob(rt);
    let mut refusals = Vec::new();
    for act in acts {
        let refusal = match act {
            DecisionAct::Orbit(act) => match checked_write_call(rt.host(), &act.tool, &act.input) {
                Err(why) => Some(why),
                Ok(_) => match rt.dry_run_tool(&act.tool, &act.input, session.clone()) {
                    Ok(found) if found.allowed && found.missing.is_empty() => None,
                    Ok(found) => Some(
                        found
                            .denial
                            .unwrap_or_else(|| format!("it lacks {}", found.missing.join(", "))),
                    ),
                    Err(error) => Some(error.to_string()),
                },
            },
            DecisionAct::Script(act) => act_card_refusal(&jobs.script_act_card(act)),
            DecisionAct::FreeForm(act) => act_card_refusal(&jobs.free_form_act_card(act)),
        };
        if let Some(why) = refusal {
            refusals.push(format!("`{}` cannot run as approved: {why}", act.target()));
        }
    }
    refusals
}
