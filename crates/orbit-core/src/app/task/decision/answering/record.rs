//! The human answer entry and its per-gate apply transaction.

use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::identity::is_automation_actor;
use orbit_types::task::{
    ACT_ALLOW_ACTOR, ACT_COUNCIL_ACTOR, ActAllowCitation, ActCouncilState, DECISION_ANSWERED_EVENT,
    DecisionAct, DecisionActApply, DecisionActState, DecisionAction, DecisionApplyRecord,
    DecisionApplyState, DecisionGate, DecisionRequest, DecisionResolution, MachineApproval,
    PilotAdmissionOperatorRecord, PilotAdmissionVerdict, TaskHistoryEntry, TaskStatus,
};

use super::act::{
    ActCalled, admit_act_answer, complete_when_every_act_applied, preflight_backlog_returns,
    run_act_apply,
};
#[cfg(feature = "test-support")]
use super::answer_checkpoint;
use super::fresh::{admit_derived_answer, evaluate_derived_answer};
use super::plugin_apply::{admit_plugin_apply, run_plugin_decision_apply};
use super::resident::resident_triage_refusal;
use super::{
    CANDIDATE_DISCARDED_NOTE, DecisionAnswerEffects, decision_comment, ensure_request_answerable,
};
use crate::app::task;
use crate::app::task::ActFailure;
use crate::app::task::TaskRecordUpdateParams;
use crate::app::task::TaskUpdateParams;
use crate::app::task::TriageTarget;
use crate::app::task::decision::act::operator_session;
use crate::app::task::decision::allow_settle::ActAllows;
use crate::app::task::decision::council::{ActCouncils, council_call_session};
use crate::app::task::decision::handoff_landing::admit_handoff_landing;
use crate::app::task::decision::listing::find_decision_request;
use crate::app::task::decision::query::local_task_decision_requests;
use crate::app::task::pilot::PilotAdmissionHold;
use crate::app::task::{TaskDispatchPort, TaskRecords, TaskResidentPort, TaskReviewPort};
use crate::app::task::{get_decision_request, get_task_decision_requests};
use crate::app::tool_call::ToolInvocationPort;
use crate::runtime::Run;

/// Who an answer is recorded as: the writer label, the surface or source
/// it arrived through, and the pre-approved line it settles, if any.
struct AnswerAuthor {
    human: bool,
    label: String,
    provenance: Option<String>,
    allowed: Option<ActAllowCitation>,
}

/// What an answer's apply step takes besides the request: the history its
/// own status update records, and the backlog returns the delivery refused
/// when read before the lock.
struct AnswerAdmission {
    resolution_history: Vec<TaskHistoryEntry>,
    backlog_refusals: Vec<String>,
}

impl ActCouncils<'_> {
    /// Answer the act request `request_id` with `answer_id` as the council of
    /// run `run_id`, whose ballots reached its threshold. The writer is
    /// `act:council`, an automation actor, and the provenance names the run.
    ///
    /// Under the holder's write lock the approval is judged again as the host's
    /// `[acts]` table reads now: refused, with nothing applied, unless the
    /// table is `on` and unchanged since the council sat, and every act of the
    /// option is still one a council may approve. A refusal leaves the request
    /// open for the operator.
    pub(in crate::app::task::decision) fn answer(
        &self,
        request_id: &str,
        answer_id: &str,
        run_id: &str,
    ) -> Result<DecisionRequest, OrbitError> {
        let rt = self.0;
        rt.stored().ensure_coordination_task_write_permitted()?;
        let mut write = task::current_task_write_provenance().unwrap_or_default();
        write.actor = Some(Box::new(crate::runtime::record_actor::actor_for_label(
            ACT_COUNCIL_ACTOR,
        )));
        task::with_task_write_provenance(write, || {
            answer_decision_request_admitted(
                rt,
                request_id,
                answer_id,
                None,
                AnswerAuthor {
                    human: false,
                    label: ACT_COUNCIL_ACTOR.to_string(),
                    provenance: Some(format!("council {run_id}")),
                    allowed: None,
                },
                (
                    |request| self.approval_admitted(request, answer_id, run_id),
                    || {},
                ),
            )
        })
    }

    /// Whether the council of run `run_id` may approve `request` with
    /// `answer_id` now.
    fn approval_admitted(
        &self,
        request: &DecisionRequest,
        answer_id: &str,
        run_id: &str,
    ) -> Result<(), OrbitError> {
        let refused = |why: String| {
            OrbitError::decision_refused(
                DecisionRefusalCode::CallerNotAllowed,
                format!(
                    "decision request `{}` was not approved by its council: {why}. Nothing was applied; it is the operator's",
                    request.id
                ),
            )
        };
        let council = request
            .act_council
            .as_deref()
            .filter(|council| council.run_id == run_id)
            .ok_or_else(|| refused(format!("run `{run_id}` is not its council run")))?;
        if council.shadow {
            return Err(refused(
                "the council sat in shadow, where its ballots are only recorded".to_string(),
            ));
        }
        if council.state != ActCouncilState::Approved || council.answer_id != answer_id {
            return Err(refused(
                "its ballots have not reached the threshold for this option".to_string(),
            ));
        }
        let plan = self.plan(request).map_err(&refused)?;
        if plan.acts.machine_approval != MachineApproval::On {
            return Err(refused(format!(
                "acts.machine_approval is {}",
                plan.acts.machine_approval
            )));
        }
        if plan.table_revision() != council.table_revision || plan.answer_id != answer_id {
            return Err(refused(
                "the [acts] table changed since the council sat".to_string(),
            ));
        }
        Ok(())
    }
}

impl ActAllows<'_> {
    /// Answer the act request `request_id` with `answer_id` as a pre-approved
    /// line: the writer is `act:allow`, an automation actor, the provenance
    /// names the entry, and the resolution records `allowed`, the entry and the
    /// words its run executes. `admit` judges the request again on the fresh
    /// read under the holder's write lock; a refusal applies nothing and leaves
    /// the request open for its approval.
    pub(in crate::app::task::decision) fn answer(
        &self,
        request_id: &str,
        answer_id: &str,
        allowed: ActAllowCitation,
        admit: impl Fn(&DecisionRequest) -> Result<(), OrbitError>,
    ) -> Result<DecisionRequest, OrbitError> {
        let rt = self.0;
        rt.stored().ensure_coordination_task_write_permitted()?;
        let mut write = task::current_task_write_provenance().unwrap_or_default();
        write.actor = Some(Box::new(crate::runtime::record_actor::actor_for_label(
            ACT_ALLOW_ACTOR,
        )));
        let provenance = Some(allowed.entry.clone());
        task::with_task_write_provenance(write, || {
            answer_decision_request_admitted(
                rt,
                request_id,
                answer_id,
                None,
                AnswerAuthor {
                    human: false,
                    label: ACT_ALLOW_ACTOR.to_string(),
                    provenance,
                    allowed: Some(allowed),
                },
                (admit, || {}),
            )
        })
    }
}

/// Apply `answer_id` to the open request `request_id` as the human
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
    if is_automation_actor(&actor_label) || actor_label.trim() == orbit_types::task::PRECEDENT_ACTOR
    {
        let who = actor_label.trim();
        let why = if who == orbit_types::task::PRECEDENT_ACTOR {
            "precedent answers are recorded only from an operator-approved corpus rule"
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
fn answer_decision_request_admitted(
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
                crate::app::port::TaskReview(rt)
                    .prepare_handoff_landing_review(&task, head.as_deref())?
            })
        }
        _ => None,
    };
    // An act's backlog return is judged against the forge and the remote
    // now, with no lock held; the lock below only reads what this found.
    let backlog_refusals = preflight_backlog_returns(rt, &located, answer_id, &actor_label)?;
    #[cfg(feature = "test-support")]
    answer_checkpoint::notify();
    let note = note
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let mut answered = None;
    let mut deferred = None;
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
                    return Err(crate::app::task::decision::handoff_landing::handoff_answer_refused(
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
            // A blocked task's reject option commits its status and this
            // answer's resolution in one store update, so the resolution
            // is composed before the apply step instead of after it.
            let rejects_blocked = request.gate == DecisionGate::BlockTriage
                && chosen_option
                    .is_some_and(|option| option.action == Some(DecisionAction::Reject));
            let early = rejects_blocked.then(|| vec![compose(&request.id, None, None).1]);
            let effects = apply_decision_answer(
                rt,
                &request,
                answer_id,
                note.as_deref(),
                &actor_label,
                provenance.as_deref(),
                AnswerAdmission {
                    resolution_history: early.clone().unwrap_or_default(),
                    backlog_refusals: backlog_refusals.clone(),
                },
            )?;
            deferred = effects.deferred_approval;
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
                crate::app::port::TaskReview(rt).resume_review_evidence(&task_id)?;
            }
            if effects.requirements_rewritten {
                let via = provenance.as_deref().unwrap_or("cli");
                super::option::request_pilot_after_decision_rewrite(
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
    // A review approval's effects on other records run only once this
    // task's lock is released.
    if let Some(effects) = deferred {
        task::run_deferred_approval_effects(rt, effects);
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
        let recorded = run_act_apply(rt.stored(), call, &mut |act| match act {
            DecisionAct::Orbit(act) => {
                // Recheck persisted acts raised before the current tool surface rules.
                crate::app::task::decision::act::checked_write_call(
                    rt.host(),
                    &act.tool,
                    &act.input,
                )
                .map_err(|message| ActFailure {
                    code: "invalid_input".into(),
                    message,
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
            DecisionAct::Script(act) => crate::app::port::TaskJob(rt)
                .start_script_act(request_id, act, &approver, &via)
                .map(|run_id| ActCalled::Started { run_id }),
            DecisionAct::FreeForm(act) => crate::app::port::TaskJob(rt)
                .start_free_form_act(request_id, act, &approver, &via)
                .map(|run_id| ActCalled::Started { run_id }),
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

fn prepare_block_triage_answer(
    rt: &Run,
    request: &DecisionRequest,
    answer_id: &str,
    chosen: &str,
    via: &str,
    note: Option<&str>,
) -> Result<(TaskUpdateParams, DecisionAnswerEffects), OrbitError> {
    if answer_id == "dismiss" {
        let comment = decision_comment(
            request,
            answer_id,
            chosen,
            via,
            note,
            "The task stays blocked for this episode.",
        );
        return Ok((
            TaskUpdateParams {
                comment: Some(comment),
                ..Default::default()
            },
            DecisionAnswerEffects::default(),
        ));
    }
    let task_id = request.task_id.as_str();
    let edit = super::option::triage_option_edit(rt.stored(), task_id, answer_id)?;
    let consequence = format!(
        "The task's {} is replaced and it returns to backlog.\nReplacement text:\n{}",
        edit.target.as_str(),
        edit.replacement
    );
    let (description, acceptance_criteria) = match edit.target {
        TriageTarget::AcceptanceCriteria => (None, Some(edit.criteria)),
        TriageTarget::Description => (Some(edit.replacement), None),
    };
    let task = task::get_task(rt.stored(), task_id)?;
    let discard_candidate = task::rewrite_strands_candidate(
        rt,
        &task,
        description.as_deref(),
        acceptance_criteria.as_deref(),
    )?;
    let consequence = if discard_candidate {
        format!("{consequence}{CANDIDATE_DISCARDED_NOTE}")
    } else {
        consequence
    };
    let comment = decision_comment(request, answer_id, chosen, via, note, &consequence);
    Ok((
        TaskUpdateParams {
            description,
            acceptance_criteria,
            comment: Some(comment),
            status: Some(TaskStatus::Backlog),
            discard_candidate,
            ..Default::default()
        },
        DecisionAnswerEffects {
            requirements_rewritten: true,
            ..Default::default()
        },
    ))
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
    if let Some(hold) = crate::app::task::pilot::pilot_admission_hold(rt.host(), task_id)?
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
/// non-empty only for a blocked task's reject option, which writes it in
/// its own status update; every other answer's caller records it after.
fn apply_decision_answer(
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
        backlog_refusals,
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
        return super::option::apply_option_answer(
            rt,
            request,
            answer,
            option,
            (note, actor_label, via),
            resolution_history,
        );
    }
    match request.gate {
        DecisionGate::BlockTriage => {
            let (params, effects) =
                prepare_block_triage_answer(rt, request, answer_id, chosen, via, note)?;
            task::update_task_as_human(rt, task_id, params, actor_label.to_string())?;
            Ok(effects)
        }
        DecisionGate::PilotAdmission => {
            let comment = prepare_pilot_admission_comment(rt, request, answer_id, via, note)?;
            task::update_task_as_human(
                rt,
                task_id,
                TaskUpdateParams {
                    comment: Some(comment),
                    ..Default::default()
                },
                actor_label.to_string(),
            )?;
            Ok(DecisionAnswerEffects::default())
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
            let (update, effects) = if request.gate == DecisionGate::ActRequest {
                admit_act_answer(
                    rt,
                    request,
                    answer_id,
                    note,
                    actor_label,
                    via,
                    backlog_refusals,
                )?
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
            match actor_label {
                ACT_COUNCIL_ACTOR => ActCouncils(rt).write_holder(task_id, update)?,
                ACT_ALLOW_ACTOR => ActAllows(rt).write_holder(task_id, update)?,
                _ => task::update_task_as_human(rt, task_id, update, actor_label.to_string())?,
            };
            Ok(effects)
        }
        DecisionGate::ProposedApproval | DecisionGate::ReviewApproval => {
            let comment = decision_comment(request, answer_id, chosen, via, note, "");
            match answer_id {
                "approve" => {
                    if request.gate == DecisionGate::ProposedApproval {
                        super::option::ensure_proposal_admissible(rt.host(), task_id)?;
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
                    task::reject_task(rt.host(), task_id, reason, Some(comment))?;
                    Ok(DecisionAnswerEffects::default())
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
            crate::app::port::TaskResident(rt).apply_resident_authority_decision_answer(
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
            crate::app::port::TaskJob(rt).answer_script_grant_decision(
                request,
                answer_id,
                actor_label,
                via,
            )?;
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
