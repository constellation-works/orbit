//! Per-gate decision answer preparation and apply transaction.

use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::task::{
    ACT_ALLOW_ACTOR, ACT_COUNCIL_ACTOR, DecisionGate, DecisionRequest,
    PilotAdmissionOperatorRecord, PilotAdmissionVerdict, TaskStatus,
};

use super::entry::AnswerAdmission;
use crate::app::port::TaskJob;
use crate::app::port::TaskResident;
use crate::app::task;
use crate::app::task::TaskUpdateParams;
use crate::app::task::decision::allow_settle::ActAllows;
use crate::app::task::decision::answering::act::admit_act_answer;
use crate::app::task::decision::answering::plugin_apply::admit_plugin_apply;
use crate::app::task::decision::answering::{DecisionAnswerEffects, decision_comment, option};
use crate::app::task::decision::council::ActCouncils;
use crate::app::task::pilot::PilotAdmissionHold;
use crate::app::task::pilot::pilot_admission_hold;
use crate::app::task::{TaskDispatchPort, TaskResidentPort};
use crate::runtime::Run;

/// A block-triage answer that carries no option of its own can only dismiss
/// the request: nothing on the request says what another one would change.
fn prepare_block_triage_answer(
    request: &DecisionRequest,
    answer_id: &str,
    chosen: &str,
    via: &str,
    note: Option<&str>,
) -> Result<TaskUpdateParams, OrbitError> {
    if answer_id != "dismiss" {
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::AnswerNotApplicable,
            format!(
                "option `{answer_id}` cannot be applied (the request records no change for it); nothing was applied and the task stays blocked"
            ),
        ));
    }
    let comment = decision_comment(
        request,
        answer_id,
        chosen,
        via,
        note,
        "The task stays blocked for this episode.",
    );
    Ok(TaskUpdateParams {
        comment: Some(comment),
        ..Default::default()
    })
}

fn prepare_pilot_admission_comment(
    rt: &Run,
    request: &DecisionRequest,
    answer_id: &str,
    via: &str,
    note: Option<&str>,
) -> Result<String, OrbitError> {
    let task_id = request.task_id.as_str();
    let verdict = match answer_id {
        value if value == PilotAdmissionVerdict::ApproveAnyway.as_str() => {
            PilotAdmissionVerdict::ApproveAnyway
        }
        value if value == PilotAdmissionVerdict::Clear.as_str() => PilotAdmissionVerdict::Clear,
        value if value == PilotAdmissionVerdict::Evaluated.as_str() => {
            PilotAdmissionVerdict::Evaluated
        }
        other => {
            return Err(OrbitError::decision_refused(
                DecisionRefusalCode::AnswerNotAllowed,
                format!("`{other}` is not a pilot-admission verdict; nothing was applied"),
            ));
        }
    };
    // Requests raised before the offer was hold-aware still list
    // `evaluated`, and older requests exist for stale holds.
    // Refuse before the comment: a successful apply is what
    // appends `decision_answered`, and these verdicts record no
    // resolution for the hold.
    if let Some(hold) = pilot_admission_hold(rt.host(), task_id)?
        && !hold.accepts_decision_answer(verdict)
    {
        let message = if matches!(hold, PilotAdmissionHold::StaleAssessment(_)) {
            format!(
                "`{answer_id}` does not resolve a stale pilot assessment, which needs a new pilot; nothing was applied"
            )
        } else if matches!(hold, PilotAdmissionHold::StableTierBreaking(_)) {
            format!(
                "`{answer_id}` does not resolve a stable-tier-breaking hold; use `clear` or `approve_anyway` instead. Nothing was applied and the request stays open"
            )
        } else {
            format!(
                "`{answer_id}` does not resolve a duplicate, already-landed or unresolved-footprint pilot hold; nothing was applied and the request stays open"
            )
        };
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::AnswerNotApplicable,
            message,
        ));
    }
    // The trusted human path records the typed resolution from
    // this comment's header; the lines after it are its evidence.
    let evidence = note.unwrap_or("The operator answered the decision request for this hold.");
    let record = PilotAdmissionOperatorRecord::from_verdict(verdict, evidence).map_err(|_| {
        OrbitError::Execution(format!(
            "pilot-admission verdict `{answer_id}` could not be recorded"
        ))
    })?;
    Ok(format!(
        "{}\nAnswered decision request {} via {via}.",
        record.comment(),
        request.id
    ))
}

/// The gate's own write for one allowed answer, as the human. The
/// caller holds the task's write lock and has already refused every
/// stale or disallowed answer. The returned effects include any
/// approval work deferred until that lock is released, and whether
/// a rewrite may need a pilot once the resolution is recorded.
/// `admission.resolution_history` is
/// non-empty only for a decision reject, which writes it in its own status
/// update; every other answer's caller records it after.
pub(super) fn apply_decision_answer(
    rt: &Run,
    request: &DecisionRequest,
    answer_id: &str,
    note: Option<&str>,
    actor_label: &str,
    provenance: Option<&str>,
    admission: AnswerAdmission,
) -> Result<DecisionAnswerEffects, OrbitError> {
    let AnswerAdmission {
        resolution_history,
        act_refusals,
        inputs,
        backlog_preflight,
        answers_reopening,
    } = admission;
    let task_id = request.task_id.as_str();
    let via = provenance.unwrap_or("operator surface");
    let chosen = request
        .answers
        .iter()
        .find(|answer| answer.id == answer_id)
        .map(|answer| answer.label.as_str())
        .unwrap_or(answer_id);
    if matches!(
        request.gate,
        DecisionGate::BlockTriage | DecisionGate::ProposedApproval
    ) && let Some(answer) = request.answers.iter().find(|answer| answer.id == answer_id)
        && let Some(option) = &answer.option
    {
        return option::apply_option_answer(
            rt,
            request,
            answer,
            option,
            (note, actor_label, via),
            AnswerAdmission {
                resolution_history,
                act_refusals,
                inputs,
                backlog_preflight,
                answers_reopening,
            },
        );
    }
    match request.gate {
        DecisionGate::BlockTriage => {
            let params = prepare_block_triage_answer(request, answer_id, chosen, via, note)?;
            let (_, update_effects) = task::update_task_as_human_deferring_effects(
                rt,
                task_id,
                params,
                actor_label.to_string(),
                None,
            )?;
            Ok(DecisionAnswerEffects {
                deferred_update: Some(update_effects),
                ..Default::default()
            })
        }
        DecisionGate::PilotAdmission => {
            let comment = prepare_pilot_admission_comment(rt, request, answer_id, via, note)?;
            let (_, update_effects) = task::update_task_as_human_deferring_effects(
                rt,
                task_id,
                TaskUpdateParams {
                    comment: Some(comment),
                    ..Default::default()
                },
                actor_label.to_string(),
                None,
            )?;
            Ok(DecisionAnswerEffects {
                deferred_update: Some(update_effects),
                ..Default::default()
            })
        }
        DecisionGate::AgentRequest | DecisionGate::ActRequest => {
            let task = task::get_task(rt.stored(), task_id)?;
            if !rt.host().is_human_crew(task.crew.as_deref()) {
                return Err(OrbitError::decision_refused(
                    DecisionRefusalCode::AnswerNotApplicable,
                    format!(
                        "task {task_id} is no longer assigned to a human crew, so its decision cannot complete it; nothing was applied and the request stays open"
                    ),
                ));
            }
            let (update, mut effects) = if request.gate == DecisionGate::ActRequest {
                admit_act_answer(rt, request, answer_id, note, actor_label, via, act_refusals)?
            } else {
                let consequence = request
                    .answer(answer_id)
                    .map(|answer| format!("Consequence: {}", answer.consequence))
                    .unwrap_or_default();
                let update = TaskUpdateParams {
                    comment: Some(decision_comment(
                        request,
                        answer_id,
                        chosen,
                        via,
                        note,
                        &consequence,
                    )),
                    status: Some(TaskStatus::Done),
                    ..Default::default()
                };
                (update, DecisionAnswerEffects::default())
            };
            let (_, update_effects) = match actor_label {
                ACT_COUNCIL_ACTOR => {
                    ActCouncils(rt).write_holder_deferring_effects(task_id, update)?
                }
                ACT_ALLOW_ACTOR => ActAllows(rt).write_holder_deferring_effects(task_id, update)?,
                _ => task::update_task_as_human_deferring_effects(
                    rt,
                    task_id,
                    update,
                    actor_label.to_string(),
                    None,
                )?,
            };
            effects.deferred_update = Some(update_effects);
            Ok(effects)
        }
        DecisionGate::ProposedApproval | DecisionGate::ReviewApproval => {
            let comment = decision_comment(request, answer_id, chosen, via, note, "");
            match answer_id {
                "approve" => {
                    if request.gate == DecisionGate::ProposedApproval {
                        option::ensure_proposal_admissible(rt.host(), task_id)?;
                    }
                    let (_, effects) = task::approve_task_guarded_deferring_effects(
                        rt,
                        task_id,
                        note.map(str::to_string),
                        Some(comment),
                    )?;
                    Ok(DecisionAnswerEffects {
                        deferred_approval: Some(effects),
                        ..Default::default()
                    })
                }
                "reject" => {
                    let reason = note
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("rejected via decision request {}", request.id));
                    let effects = task::reject_task_for_decision(
                        rt.stored(),
                        task_id,
                        reason,
                        Some(comment),
                        false,
                        answers_reopening,
                        resolution_history,
                    )?;
                    Ok(DecisionAnswerEffects {
                        deferred_approval: Some(effects),
                        ..Default::default()
                    })
                }
                other => Err(OrbitError::decision_refused(
                    DecisionRefusalCode::AnswerNotAllowed,
                    format!("`{other}` is not an approval answer; nothing was applied"),
                )),
            }
        }
        // [ORB-22808] Decision assistance was removed: a review request
        // recorded before then can no longer be answered.
        DecisionGate::ModelAnswerReview => Err(OrbitError::decision_refused(
            DecisionRefusalCode::AnswerNotApplicable,
            format!(
                "decision request `{}` reviews a model answer, and decision assistance was \
                 removed; reverse the answered request with `orbit decision reverse` \
                 instead. Nothing was applied",
                request.id
            ),
        )),
        DecisionGate::ResidentAuthority => {
            TaskResident(rt).apply_resident_authority_decision_answer(
                request,
                answer_id,
                actor_label,
            )?;
            Ok(DecisionAnswerEffects::default())
        }
        DecisionGate::PluginRequest => Ok(DecisionAnswerEffects {
            plugin_apply: Some(admit_plugin_apply(
                rt,
                request,
                answer_id,
                note,
                actor_label,
                via,
            )?),
            ..Default::default()
        }),
        DecisionGate::ScriptGrant => {
            TaskJob(rt).answer_script_grant_decision(request, answer_id, actor_label, via)?;
            Ok(DecisionAnswerEffects::default())
        }
        // Resident consensus is gone: its requests stay readable, and
        // nothing answers them.
        DecisionGate::ConsensusDecision | DecisionGate::ConsensusCall => {
            Err(OrbitError::decision_refused(
                DecisionRefusalCode::AnswerNotApplicable,
                "resident consensus has been removed, so this request takes no answer",
            ))
        }
    }
}
