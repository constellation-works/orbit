//! Answer author/admission wrappers and the shared answer entry flow.

use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::identity::is_automation_actor;
use orbit_types::task::{
    ACT_COUNCIL_ACTOR, ActAllowCitation, DECISION_ANSWERED_EVENT, DecisionAct, DecisionActApply,
    DecisionActState, DecisionAction, DecisionApplyRecord, DecisionApplyState, DecisionGate,
    DecisionRequest, DecisionResolution, TaskHistoryEntry,
};

use super::apply::apply_decision_answer;
use crate::app::port::TaskJob;
use crate::app::port::TaskReview;
use crate::app::task;
use crate::app::task::ActFailure;
use crate::app::task::TaskRecordUpdateParams;
use crate::app::task::decision::act::checked_write_call;
use crate::app::task::decision::act::operator_session;
use crate::app::task::decision::admissibility::ensure_waiting_advice_holds;
use crate::app::task::decision::answering::act::{
    ActCalled, complete_when_every_act_applied, preflight_acts, run_act_apply,
};
#[cfg(feature = "test-support")]
use crate::app::task::decision::answering::answer_checkpoint;
use crate::app::task::decision::answering::fresh::{admit_derived_answer, evaluate_derived_answer};
use crate::app::task::decision::answering::option::OptionBacklogPreflight;
use crate::app::task::decision::answering::plugin_apply::run_plugin_decision_apply;
use crate::app::task::decision::answering::resident::resident_triage_refusal;
use crate::app::task::decision::answering::{decision_comment, ensure_request_answerable, option};
use crate::app::task::decision::approval::ensure_council_may_call;
use crate::app::task::decision::council::council_call_session;
use crate::app::task::decision::handoff_landing::admit_handoff_landing;
use crate::app::task::decision::handoff_landing::handoff_answer_refused;
use crate::app::task::decision::listing::find_decision_request;
use crate::app::task::decision::query::{DecisionInputs, local_task_decision_requests};
use crate::app::task::get_decision_request;
use crate::app::task::get_task_decision_requests;
use crate::app::task::{TaskDispatchPort, TaskRecords, TaskReviewPort};
use crate::app::tool_call::ToolInvocationPort;
use crate::runtime::Run;

/// Who an answer is recorded as: the writer label, the surface or source
/// it arrived through, and the pre-approved line it settles, if any.
pub(super) struct AnswerAuthor {
    pub(super) human: bool,
    pub(super) label: String,
    pub(super) provenance: Option<String>,
    pub(super) allowed: Option<ActAllowCitation>,
}

/// What an answer's apply step takes besides the request: the history its
/// own status update records, the calls that would be refused when read
/// before the lock, the local inputs observed under the lock, and any
/// block-triage backlog-return preflight captured ahead of the lock.
pub(in crate::app::task::decision::answering) struct AnswerAdmission {
    pub(in crate::app::task::decision::answering) resolution_history: Vec<TaskHistoryEntry>,
    pub(in crate::app::task::decision::answering) act_refusals: Vec<String>,
    pub(in crate::app::task::decision::answering) inputs: DecisionInputs,
    pub(in crate::app::task::decision::answering) backlog_preflight: Option<OptionBacklogPreflight>,
    pub(in crate::app::task::decision::answering) answers_reopening: bool,
}

/// Apply `answer_id` to `request_id` on behalf of the human
/// `actor_label`, returning the request as it then reads (`answered`).
///
/// `provenance` names the surface the answer arrived through (for
/// example `cli` or `dashboard`); it is recorded in the resolution
/// and the answer comment, never in the writer label, which stays the
/// human's. This is deliberately the one apply step: a delegated
/// channel later submits through it after its own checks, and no
/// surface re-implements what an answer means per gate.
///
/// A `plugin_request` answer applies in two phases (design
/// `docs/design/human-decision-channel/2_design.md` §12.4): under the
/// task's write lock the answer is recorded with a `pending` apply
/// block, which makes it final; with the lock released the plugin's
/// apply tool runs once and its outcome is appended as
/// `decision_applied`. Nothing retries a failed or unknown apply.
pub fn answer_decision_request_as_human(
    rt: &Run,
    request_id: &str,
    answer_id: &str,
    note: Option<String>,
    actor_label: String,
    provenance: Option<String>,
) -> Result<DecisionRequest, OrbitError> {
    answer_decision_request_as_human_with_commit_hook(
        rt,
        request_id,
        answer_id,
        note,
        actor_label,
        provenance,
        || {},
    )
}

/// Hold a caller's synchronization until the answer is durable, then
/// release it before post-commit effects (including plugin calls).
pub(crate) fn answer_decision_request_as_human_with_commit_hook(
    rt: &Run,
    request_id: &str,
    answer_id: &str,
    note: Option<String>,
    actor_label: String,
    provenance: Option<String>,
    after_commit: impl FnOnce(),
) -> Result<DecisionRequest, OrbitError> {
    answer_decision_request_as_human_admitted(
        rt,
        request_id,
        answer_id,
        note,
        actor_label,
        provenance,
        (|_| Ok(()), after_commit),
    )
}

pub(crate) fn answer_decision_request_as_human_admitted(
    rt: &Run,
    request_id: &str,
    answer_id: &str,
    note: Option<String>,
    actor_label: String,
    provenance: Option<String>,
    hooks: (
        impl Fn(&DecisionRequest) -> Result<(), OrbitError>,
        impl FnOnce(),
    ),
) -> Result<DecisionRequest, OrbitError> {
    let (admit, after_commit) = hooks;
    if rt.base().decision_process_confined() {
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::CallerNotAllowed,
            "Answer this decision from an unconfined operator session.".to_string(),
        ));
    }
    if let Err(error) = rt.stored().ensure_coordination_task_write_permitted() {
        // Replicas cannot inspect authoritative requests, so direct every answer
        // to the owner. A claimed worker can still identify plugin requests
        // through its owner route. No replica task read is attempted.
        let plugin_request = rt.base().role().is_replica()
            || get_decision_request(rt, request_id)
                .ok()
                .flatten()
                .is_some_and(|request| request.gate == DecisionGate::PluginRequest);
        return Err(if plugin_request {
            OrbitError::decision_refused(
                DecisionRefusalCode::HostNotOwner,
                format!(
                    "decision request `{request_id}` can be answered only on the host that owns its task: {error}"
                ),
            )
        } else {
            error
        });
    }
    if is_automation_actor(&actor_label)
        || orbit_types::identity::is_unattributed_actor(&actor_label)
        || actor_label.trim() == orbit_types::task::PRECEDENT_ACTOR
    {
        let who = actor_label.trim();
        let why = if who == orbit_types::task::PRECEDENT_ACTOR {
            "precedent answers are recorded only from an operator-approved corpus rule"
        } else if orbit_types::identity::is_unattributed_actor(who) {
            "is unidentified"
        } else {
            "is automation"
        };
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::CallerNotAllowed,
            format!(
                "decision request `{request_id}` is answered by a human; `{who}` {why}, so nothing was applied"
            ),
        ));
    }
    let mut write = task::current_task_write_provenance().unwrap_or_default();
    if write.actor.is_none()
        && matches!(actor_label.as_str(), "human" | "operator")
        && let Some(label) = rt.base().actor().named_human(rt.base().env())
    {
        write.actor = Some(Box::new(orbit_types::identity::RecordActor::new(
            orbit_types::identity::RecordActorKind::Human,
            label,
        )));
    }
    task::with_task_write_provenance(write, || {
        answer_decision_request_admitted(
            rt,
            request_id,
            answer_id,
            note,
            AnswerAuthor {
                human: true,
                label: actor_label,
                provenance,
                allowed: None,
            },
            (admit, after_commit),
        )
    })
}

/// Answer `request_id` with `answer_id` as the resident cycle whose run
/// identity is `actor_label` and whose ledger key is `action_key`. The
/// cycle guard has already checked the live grant holds `answer_triage`.
pub(crate) fn answer_final_recovery_triage_as_resident(
    rt: &Run,
    request_id: &str,
    answer_id: &str,
    note: Option<String>,
    actor_label: &str,
    action_key: &str,
) -> Result<DecisionRequest, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    answer_decision_request_admitted(
        rt,
        request_id,
        answer_id,
        note,
        AnswerAuthor {
            human: false,
            label: actor_label.to_string(),
            provenance: Some(format!("resident {action_key}")),
            allowed: None,
        },
        (
            |request| {
                if let Some(reason) = resident_triage_refusal(request) {
                    return Err(OrbitError::decision_refused(
                        DecisionRefusalCode::CallerNotAllowed,
                        format!(
                            "resident_answer_refused: decision request `{}` {reason}, so it requires the operator; nothing was applied",
                            request.id
                        ),
                    ));
                }
                if request.recommended.as_deref() != Some(answer_id) {
                    return Err(OrbitError::decision_refused(
                        DecisionRefusalCode::AnswerNotAllowed,
                        format!(
                            "resident_answer_refused: a resident answers decision request `{}` only with its recommended answer `{}`; nothing was applied",
                            request.id,
                            request.recommended.as_deref().unwrap_or("(none)")
                        ),
                    ));
                }
                Ok(())
            },
            || {},
        ),
    )
}

/// The one apply step behind every answer entry. `admit` judges the
/// request again on the fresh read under the task's write lock, after
/// the request is known answerable with `answer_id` and before anything
/// applies; the caller has already refused any writer label its entry
/// does not accept.
pub(super) fn answer_decision_request_admitted(
    rt: &Run,
    request_id: &str,
    answer_id: &str,
    note: Option<String>,
    author: AnswerAuthor,
    hooks: (
        impl Fn(&DecisionRequest) -> Result<(), OrbitError>,
        impl FnOnce(),
    ),
) -> Result<DecisionRequest, OrbitError> {
    let AnswerAuthor {
        human,
        label: actor_label,
        provenance,
        allowed,
    } = author;
    let (admit, after_commit) = hooks;
    let not_found = || {
        OrbitError::decision_refused(
            DecisionRefusalCode::RequestNotFound,
            format!("no decision request `{request_id}` in this workspace"),
        )
    };
    // The local lookup only locates the request's task. Its state,
    // binding, expiry and allowed answers are judged again below on a
    // fresh read under that task's write lock, which the gate's effect
    // and the `decision_answered` record share: a task edit that lands
    // after this lookup supersedes the request before anything applies.
    // A landing answer merges with the lock released: its refreshed-head
    // review, which may fetch, is judged before the admission lock and again
    // before the pre-merge fence. Each lock only re-checks local inputs, and
    // the completion write takes the lock again after the merge.
    let (task_id, located) =
        find_decision_request(rt, request_id, None, false)?.ok_or_else(not_found)?;
    if provenance.as_deref() == Some("dashboard") {
        admit(&located)?;
    }
    // Orbit's advice to keep the task blocked is checked again at the press:
    // another answer may have become possible since it was shown. The check can
    // read the forge, so it runs here, and only for a caller this request
    // admits; its refusal waits for the locked admission, so request-state and
    // caller refusals come first.
    let mut advice_refusal = match admit(&located) {
        Ok(()) => ensure_waiting_advice_holds(rt, &located, answer_id).err(),
        Err(_) => None,
    };
    // An answer derived from candidate, review or forge evidence is judged
    // eligible from fresh evidence now, with no lock held, whatever the
    // caller last saw; the lock below admits it only on unchanged inputs.
    let derived = evaluate_derived_answer(rt, &task_id, request_id, answer_id)?;
    // The landing review, including any refreshed-head fetch, is captured
    // before the lock. The checkpoint below can still change local records;
    // the lock re-checks them and does not fetch.
    let landing_review = match derived.as_ref() {
        Some(derived)
            if derived
                .answer
                .option
                .as_ref()
                .is_some_and(|option| option.action == Some(DecisionAction::Land)) =>
        {
            Some({
                let task = task::get_task(rt.stored(), &task_id)?;
                let head = task::handoff_receipt(rt, &task)?.map(|receipt| receipt.head_sha);
                TaskReview(rt).prepare_handoff_landing_review(&task, head.as_deref())?
            })
        }
        _ => None,
    };
    // An act's backlog return is judged against the forge and the remote
    // now, with no lock held; the lock below only reads what this found.
    let act_refusals = preflight_acts(rt, &located, answer_id, &actor_label)?;
    // A block-triage option's rewrite candidate-stranding and published
    // backlog-return authentication read the forge and remote Git now, with
    // no lock held; the lock below admits them only on unchanged local inputs.
    let mut backlog_preflight = option::preflight_option_backlog_return(
        rt,
        &task_id,
        request_id,
        answer_id,
        derived.as_ref(),
    )?;
    #[cfg(feature = "test-support")]
    answer_checkpoint::notify();
    let note = note
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let mut answered = None;
    let mut deferred = None;
    let mut deferred_update = None;
    let mut plugin_apply = None;
    let mut act_apply = None;
    let mut landing = None;
    // The resolution an answer records. A landing answer composes it in its
    // completion write, after the merge, so its time is the completion's.
    let compose = |request_id: &str,
                   apply: Option<DecisionApplyRecord>,
                   act_apply: Option<DecisionActApply>| {
        let now = chrono::Utc::now();
        let resolution = DecisionResolution {
            act_apply,
            actor: None,
            request_id: request_id.to_string(),
            answer_id: answer_id.to_string(),
            answered_by: actor_label.clone(),
            provenance: provenance.clone(),
            consensus_source: None,
            note: note.clone(),
            answered_at: now,
            precedent: None,
            model: None,
            confirmation: None,
            apply,
            allowed: allowed.clone(),
        };
        let entry = TaskHistoryEntry::new(now, actor_label.clone(), DECISION_ANSWERED_EVENT)
            .with_note(serde_json::to_string(&resolution).ok())
            .with_operation_id(Some(request_id.to_string()));
        (resolution, entry)
    };
    rt.stored().stores()
        .tasks()
        .with_task_write_lock(&task_id, &mut || {
            // Local records only. A landing review's fetch already ran; this
            // lock re-checks the receipt head, certificate identity and digest.
            let local = local_task_decision_requests(rt, &task_id)?;
            let inputs = local.inputs.clone();
            let request =
                admit_derived_answer(local, &task_id, request_id, answer_id, derived.as_ref())?
                    .ok_or_else(not_found)?;
            ensure_request_answerable(&request, answer_id)?;
            admit(&request)?;
            if let Some(refusal) = advice_refusal.take() {
                return Err(refusal);
            }
            let chosen_option = request
                .answers
                .iter()
                .find(|answer| answer.id == answer_id)
                .and_then(|answer| answer.option.as_ref());
            if chosen_option.is_some_and(|option| option.action == Some(DecisionAction::Land)) {
                // Judge every local refusal now; the forge calls and the
                // merge run once this lock is released. The refreshed-head
                // fetch already ran; `review` is that judgement.
                let Some(review) = landing_review.as_ref() else {
                    return Err(handoff_answer_refused(
                        "required pre-landing review has not settled for this candidate; requeue it",
                    ));
                };
                landing = Some(admit_handoff_landing(
                    rt, &request, answer_id, inputs, review,
                )?);
                return Ok(());
            }
            if let Some(binding) =
                task::warning_approval::binding(rt.stored(), &request, answer_id)?
            {
                if !human {
                    return Err(OrbitError::decision_refused(DecisionRefusalCode::CallerNotAllowed,
                        "Only a human can resolve a pilot warning by approving a proposal."));
                }
                let answer = request.answer(answer_id).ok_or_else(not_found)?;
                let evidence = decision_comment(
                    &request,
                    answer_id,
                    &answer.label,
                    provenance.as_deref().unwrap_or("operator surface"),
                    note.as_deref(),
                    &answer.consequence,
                );
                let (comment, resolution) =
                    binding.resolve(rt.host(), &request, &actor_label, &evidence)?;
                let (_, effects) = task::transition::approve_with_history(
                    rt,
                    &task_id,
                    note.clone(),
                    Some(comment),
                    vec![resolution, compose(&request.id, None, None).1],
                )?;
                deferred = Some(effects);
                answered = local_task_decision_requests(rt, &task_id)?
                    .requests
                    .into_iter()
                    .find(|candidate| candidate.id == request.id);
                return Ok(());
            }
            // Every decision reject commits its status and this answer's
            // resolution in one store update, so the resolution is composed
            // before the apply step instead of after it.
            let rejects_decision = chosen_option
                .is_some_and(|option| option.action == Some(DecisionAction::Reject))
                || (matches!(
                    request.gate,
                    DecisionGate::ProposedApproval | DecisionGate::ReviewApproval
                ) && chosen_option.is_none()
                    && answer_id == "reject");
            let early = rejects_decision.then(|| vec![compose(&request.id, None, None).1]);
            let effects = apply_decision_answer(
                rt,
                &request,
                answer_id,
                note.as_deref(),
                &actor_label,
                provenance.as_deref(),
                AnswerAdmission {
                    resolution_history: early.clone().unwrap_or_default(),
                    act_refusals: act_refusals.clone(),
                    inputs,
                    backlog_preflight: backlog_preflight.take(),
                    answers_reopening: human,
                },
            )?;
            deferred = effects.deferred_approval;
            deferred_update = effects.deferred_update;
            plugin_apply = effects.plugin_apply;
            act_apply = effects.act_apply;
            if early.is_none() {
                let apply = plugin_apply.as_ref().map(|call| call.record.clone());
                let acts = act_apply.as_ref().map(|call| call.record.clone());
                let entry = compose(&request.id, apply, acts).1;
                rt.stored().stores().task_records().update(
                    &task_id,
                    TaskRecordUpdateParams {
                        actor: actor_label.clone(),
                        append_history: vec![entry],
                        ..Default::default()
                    },
                )?;
            }
            // The answer is in history, so the block-triage request now
            // reads as answered. Requeue only then: the receipt has to be
            // the latest status decision for the held candidate.
            if effects.resume_owner_evidence {
                TaskReview(rt).resume_review_evidence(&task_id)?;
            }
            if effects.requirements_rewritten {
                let via = provenance.as_deref().unwrap_or("cli");
                option::request_pilot_after_decision_rewrite(
                    rt,
                    &task_id,
                    &actor_label,
                    via,
                );
            }
            answered = local_task_decision_requests(rt, &task_id)?
                .requests
                .into_iter()
                .find(|candidate| candidate.id == request.id);
            Ok(())
        })?;
    // A landing answer is durable only once its completion write lands, so
    // the caller's synchronization is held until then.
    if let Some(landing) = landing {
        landing.land_handoff_decision(|| compose(request_id, None, None))?;
        answered = get_task_decision_requests(rt, &task_id)?
            .into_iter()
            .find(|candidate| candidate.id == request_id);
    }
    after_commit();
    // An approval, rejection or task update's effects on other records and
    // the forge run only once this task's lock is released.
    if let Some(effects) = deferred {
        task::run_deferred_approval_effects(rt, effects);
    }
    if let Some(effects) = deferred_update {
        task::run_deferred_task_update_effects(rt, effects);
    }
    if let Some(call) = plugin_apply {
        let task_id = call.task_id.clone();
        let recorded = run_plugin_decision_apply(rt, call);
        answered = get_task_decision_requests(rt, &task_id)?
            .into_iter()
            .find(|candidate| candidate.id == request_id);
        // An apply whose outcome could not be written cannot say whether
        // its effect happened.
        if !recorded
            && let Some(apply) = answered
                .as_mut()
                .and_then(|request| request.resolution.as_mut())
                .and_then(|resolution| resolution.apply.as_mut())
            && apply.state == DecisionApplyState::Pending
        {
            apply.state = DecisionApplyState::Unknown;
        }
    }
    if let Some(call) = act_apply {
        let task_id = call.task_id.clone();
        let approver = call.approver.clone();
        let via = provenance.as_deref().unwrap_or("cli").to_string();
        let call_act = |act: &DecisionAct| match act {
            DecisionAct::Orbit(act) => {
                // Recheck persisted acts raised before the current tool surface rules.
                checked_write_call(rt.host(), &act.tool, &act.input).map_err(|message| {
                    ActFailure {
                        code: "invalid_input".into(),
                        message,
                    }
                })?;
                // The approved bytes, unchanged: the digest binds exactly this call.
                // A council's call holds the operator capability by
                // delegation and writes as `act:council`, under the write
                // provenance its approval set.
                let session = if approver == ACT_COUNCIL_ACTOR {
                    council_call_session(rt.stored(), request_id, act).map_err(|error| ActFailure {
                        code: error.wire_code().to_string(),
                        message: format!(
                            "the council's use of the operator capability could not be audited, \
                             so the call was not made: {error}"
                        ),
                    })?
                } else {
                    operator_session(rt.base())
                };
                rt.run_tool_command_with_session(&act.tool, act.input.clone(), None, None, session)
                    .map(|_| ActCalled::Applied)
                    .map_err(|error| ActFailure {
                        code: error.wire_code().to_string(),
                        message: error.to_string(),
                    })
            }
            DecisionAct::Script(act) => TaskJob(rt)
                .start_script_act(request_id, act, &approver, &via)
                .map(|run_id| ActCalled::Started { run_id }),
            DecisionAct::FreeForm(act) => TaskJob(rt)
                .start_free_form_act(request_id, act, &approver, &via)
                .map(|run_id| ActCalled::Started { run_id }),
        };
        let recorded = run_act_apply(rt.stored(), call, &mut |act| {
            if approver == ACT_COUNCIL_ACTOR {
                ensure_council_may_call(rt.host(), act)?;
            }
            call_act(act)
        });
        if recorded {
            complete_when_every_act_applied(rt, &task_id, request_id);
        }
        answered = get_task_decision_requests(rt, &task_id)?
            .into_iter()
            .find(|candidate| candidate.id == request_id);
        // Acts whose rows could not be written cannot say whether they ran.
        if !recorded
            && let Some(rows) = answered
                .as_mut()
                .and_then(|request| request.resolution.as_mut())
                .and_then(|resolution| resolution.act_apply.as_mut())
        {
            for row in rows
                .rows
                .iter_mut()
                .filter(|row| row.state == DecisionActState::Pending)
            {
                row.state = DecisionActState::Unknown;
            }
        }
    }
    answered.ok_or_else(|| {
        OrbitError::Execution(format!(
            "decision request `{request_id}` vanished after its answer was applied"
        ))
    })
}
