//! The human answer entry and its per-gate apply transaction.

use orbit_common::security::redaction::redact_sensitive_env_text;
use orbit_common::security::release::sha256_hex;
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::identity::is_automation_actor;
use orbit_types::task::{
    DECISION_ANSWERED_EVENT, DECISION_APPLIED_EVENT, DecisionAction, DecisionApplied,
    DecisionApplyOutcome, DecisionApplyProvenance, DecisionApplyRecord, DecisionApplyState,
    DecisionGate, DecisionRequest, DecisionResolution, PilotAdmissionOperatorRecord,
    PilotAdmissionVerdict, TaskHistoryEntry, TaskStatus,
};
use serde_json::{Value, json};

#[cfg(feature = "test-support")]
use super::answer_checkpoint;
use super::resident::resident_triage_refusal;
use super::{
    CANDIDATE_DISCARDED_NOTE, DecisionAnswerEffects, PluginApplyCall, decision_comment,
    ensure_request_answerable,
};
use crate::OrbitRuntime;
use crate::application::task::TaskRecordUpdateParams;
use crate::application::task::helpers::SYSTEM_ACTOR_LABEL;
use crate::application::task::lifecycle::is_application_consent_actor;
use crate::application::task::params::TaskUpdateParams;
use crate::application::task::{
    ApplyToolAllowlist, PilotAdmissionHold, TaskCorpusPort, TaskJobPort, TaskPluginApplyPort,
    TaskRecords, TaskResidentPort, TaskReviewPort, TriageTarget,
};

/// Longest one-line apply outcome summary a `decision_applied` entry keeps.
const APPLY_SUMMARY_MAX_CHARS: usize = 300;

impl OrbitRuntime {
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
        &self,
        request_id: &str,
        answer_id: &str,
        note: Option<String>,
        actor_label: String,
        provenance: Option<String>,
    ) -> Result<DecisionRequest, OrbitError> {
        self.answer_decision_request_as_human_with_commit_hook(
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
        &self,
        request_id: &str,
        answer_id: &str,
        note: Option<String>,
        actor_label: String,
        provenance: Option<String>,
        after_commit: impl FnOnce(),
    ) -> Result<DecisionRequest, OrbitError> {
        if let Err(error) = self.ensure_coordination_task_write_permitted() {
            // Replicas cannot inspect authoritative requests, so direct every answer
            // to the owner. A claimed worker can still identify plugin requests
            // through its owner route. No replica task read is attempted.
            let plugin_request = self.role().is_replica()
                || self
                    .get_decision_request(request_id)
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
            || actor_label.trim() == orbit_types::task::PRECEDENT_ACTOR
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
        self.answer_decision_request_admitted(
            request_id,
            answer_id,
            note,
            actor_label,
            provenance,
            (|_| Ok(()), after_commit),
        )
    }

    /// Answer `request_id` with `answer_id` as the resident cycle whose run
    /// identity is `actor_label` and whose ledger key is `action_key`. The
    /// cycle guard has already checked the live grant holds `answer_triage`.
    pub(crate) fn answer_final_recovery_triage_as_resident(
        &self,
        request_id: &str,
        answer_id: &str,
        note: Option<String>,
        actor_label: &str,
        action_key: &str,
    ) -> Result<DecisionRequest, OrbitError> {
        self.ensure_coordination_task_write_permitted()?;
        self.answer_decision_request_admitted(
            request_id,
            answer_id,
            note,
            actor_label.to_string(),
            Some(format!("resident {action_key}")),
            (|request| {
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
            }, || {}),
        )
    }

    /// The one apply step behind every answer entry. `admit` judges the
    /// request again on the fresh read under the task's write lock, after
    /// the request is known answerable with `answer_id` and before anything
    /// applies; the caller has already refused any writer label its entry
    /// does not accept.
    pub(super) fn answer_decision_request_admitted(
        &self,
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
        let not_found = || {
            OrbitError::decision_refused(
                DecisionRefusalCode::RequestNotFound,
                format!("no decision request `{request_id}` in this workspace"),
            )
        };
        // The workspace scan only locates the request's task. Its state,
        // binding, expiry and allowed answers are judged again below on a
        // fresh read under that task's write lock, which the gate's effect
        // and the `decision_answered` record share: a task edit that lands
        // after this lookup supersedes the request before anything applies.
        let task_id = self
            .get_decision_request(request_id)?
            .ok_or_else(not_found)?
            .task_id;
        #[cfg(feature = "test-support")]
        answer_checkpoint::notify();
        let note = note
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let mut answered = None;
        let mut deferred = None;
        let mut plugin_apply = None;
        self.stores()
            .tasks()
            .with_task_write_lock(&task_id, &mut || {
                let request = self
                    .get_task_decision_requests(&task_id)?
                    .into_iter()
                    .find(|candidate| candidate.id == request_id)
                    .ok_or_else(not_found)?;
                ensure_request_answerable(&request, answer_id)?;
                admit(&request)?;
                let chosen_option = request
                    .answers
                    .iter()
                    .find(|answer| answer.id == answer_id)
                    .and_then(|answer| answer.option.as_ref());
                let lands_handoff =
                    chosen_option.is_some_and(|option| option.action == Some(DecisionAction::Land));
                // A blocked task's reject option commits its status and this
                // answer's resolution in one store update, so the resolution
                // is composed before the apply step instead of after it.
                let rejects_blocked = request.gate == DecisionGate::BlockTriage
                    && chosen_option
                        .is_some_and(|option| option.action == Some(DecisionAction::Reject));
                let compose = |apply: Option<DecisionApplyRecord>| -> Result<_, OrbitError> {
                    let now = chrono::Utc::now();
                    let resolution = DecisionResolution {
                        request_id: request.id.clone(),
                        answer_id: answer_id.to_string(),
                        answered_by: actor_label.clone(),
                        provenance: provenance.clone(),
                        note: note.clone(),
                        answered_at: now,
                        precedent: None,
                        model: None,
                        confirmation: None,
                        apply,
                    };
                    let entry = TaskHistoryEntry {
                        at: now,
                        by: actor_label.clone(),
                        event: DECISION_ANSWERED_EVENT.to_string(),
                        note: serde_json::to_string(&resolution).ok(),
                        from_status: None,
                        to_status: None,
                        operation_id: Some(request.id.clone()),
                        decision: None,
                        surface: None,
                        caller: None,
                    };
                    let corpus_append = crate::app::port::TaskCorpus { rt: self }
                        .task_corpus_append_for_decision(&request, &resolution)?;
                    Ok((resolution, entry, corpus_append))
                };
                let early = if rejects_blocked {
                    let (_, entry, corpus_append) = compose(None)?;
                    Some(
                        std::iter::once(entry)
                            .chain(corpus_append)
                            .collect::<Vec<_>>(),
                    )
                } else {
                    None
                };
                let effects = if lands_handoff {
                    DecisionAnswerEffects::default()
                } else {
                    self.apply_decision_answer(
                        &request,
                        answer_id,
                        note.as_deref(),
                        &actor_label,
                        provenance.as_deref(),
                        early.clone().unwrap_or_default(),
                    )?
                };
                deferred = effects.deferred_approval;
                plugin_apply = effects.plugin_apply;
                if early.is_none() {
                    let apply = plugin_apply.as_ref().map(|call| call.record.clone());
                    let (resolution, entry, corpus_append) = compose(apply)?;
                    if lands_handoff {
                        self.land_handoff_decision(&request, &resolution, entry, corpus_append)?;
                    } else {
                        self.stores().task_records().update(
                            &task_id,
                            TaskRecordUpdateParams {
                                actor: actor_label.clone(),
                                append_history: std::iter::once(entry)
                                    .chain(corpus_append)
                                    .collect(),
                                ..Default::default()
                            },
                        )?;
                    }
                }
                // The answer is in history, so the block-triage request now
                // reads as answered. Requeue only then: the receipt has to be
                // the latest status decision for the held candidate.
                if effects.resume_owner_evidence {
                    crate::app::port::TaskReview(self).resume_review_evidence(&task_id)?;
                }
                if effects.requirements_rewritten {
                    self.request_pilot_after_decision_rewrite(&task_id, &actor_label);
                }
                answered = self
                    .get_task_decision_requests(&task_id)?
                    .into_iter()
                    .find(|candidate| candidate.id == request.id);
                Ok(())
            })?;
        after_commit();
        // A review approval's effects on other records run only once this
        // task's lock is released.
        if let Some(effects) = deferred {
            self.run_deferred_approval_effects(effects);
        }
        if let Some(call) = plugin_apply {
            let task_id = call.task_id.clone();
            let recorded = self.run_plugin_decision_apply(call);
            answered = self
                .get_task_decision_requests(&task_id)?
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
        answered.ok_or_else(|| {
            OrbitError::Execution(format!(
                "decision request `{request_id}` vanished after its answer was applied"
            ))
        })
    }

    /// The gate's own write for one allowed answer, as the human. The
    /// caller holds the task's write lock and has already refused every
    /// stale or disallowed answer. The returned effects include any
    /// approval work deferred until that lock is released, and whether
    /// a rewrite may need a pilot once the resolution is recorded.
    /// `resolution_history` is
    /// non-empty only for a blocked task's reject option, which writes it in
    /// its own status update; every other answer's caller records it after.
    fn apply_decision_answer(
        &self,
        request: &DecisionRequest,
        answer_id: &str,
        note: Option<&str>,
        actor_label: &str,
        provenance: Option<&str>,
        resolution_history: Vec<TaskHistoryEntry>,
    ) -> Result<DecisionAnswerEffects, OrbitError> {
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
            return self.apply_option_answer(
                request,
                answer,
                option,
                (note, actor_label, via),
                resolution_history,
            );
        }
        match request.gate {
            DecisionGate::BlockTriage => {
                if answer_id == "dismiss" {
                    let comment = decision_comment(
                        request,
                        answer_id,
                        chosen,
                        via,
                        note,
                        "The task stays blocked for this episode.",
                    );
                    self.update_task_as_human(
                        task_id,
                        TaskUpdateParams {
                            comment: Some(comment),
                            ..Default::default()
                        },
                        actor_label.to_string(),
                    )?;
                    return Ok(DecisionAnswerEffects::default());
                }
                let edit = self.triage_option_edit(task_id, answer_id)?;
                let consequence = format!(
                    "The task's {} is replaced and it returns to backlog.\nReplacement text:\n{}",
                    edit.target.as_str(),
                    edit.replacement
                );
                let mut params = TaskUpdateParams {
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                };
                match edit.target {
                    TriageTarget::AcceptanceCriteria => {
                        params.acceptance_criteria = Some(edit.criteria);
                    }
                    TriageTarget::Description => params.description = Some(edit.replacement),
                }
                let task = self.get_task(task_id)?;
                params.discard_candidate = self.rewrite_strands_candidate(
                    &task,
                    params.description.as_deref(),
                    params.acceptance_criteria.as_deref(),
                )?;
                let consequence = if params.discard_candidate {
                    format!("{consequence}{CANDIDATE_DISCARDED_NOTE}")
                } else {
                    consequence
                };
                params.comment = Some(decision_comment(
                    request,
                    answer_id,
                    chosen,
                    via,
                    note,
                    &consequence,
                ));
                self.update_task_as_human(task_id, params, actor_label.to_string())?;
                Ok(DecisionAnswerEffects {
                    requirements_rewritten: true,
                    ..Default::default()
                })
            }
            DecisionGate::PilotAdmission => {
                let verdict = match answer_id {
                    value if value == PilotAdmissionVerdict::ApproveAnyway.as_str() => {
                        PilotAdmissionVerdict::ApproveAnyway
                    }
                    value if value == PilotAdmissionVerdict::Clear.as_str() => {
                        PilotAdmissionVerdict::Clear
                    }
                    value if value == PilotAdmissionVerdict::Evaluated.as_str() => {
                        PilotAdmissionVerdict::Evaluated
                    }
                    other => {
                        return Err(OrbitError::decision_refused(
                            DecisionRefusalCode::AnswerNotAllowed,
                            format!(
                                "`{other}` is not a pilot-admission verdict; nothing was applied"
                            ),
                        ));
                    }
                };
                // Requests raised before the offer was hold-aware still list
                // `evaluated`, and older requests exist for stale holds.
                // Refuse before the comment: a successful apply is what
                // appends `decision_answered`, and these verdicts record no
                // resolution for the hold.
                if let Some(hold) = self.pilot_admission_hold(task_id)?
                    && !hold.accepts_decision_answer(verdict)
                {
                    let message = if matches!(hold, PilotAdmissionHold::StaleAssessment(_)) {
                        format!(
                            "`{answer_id}` does not resolve a stale pilot assessment, which needs a new pilot; nothing was applied"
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
                let evidence =
                    note.unwrap_or("The operator answered the decision request for this hold.");
                let record = PilotAdmissionOperatorRecord::from_verdict(verdict, evidence)
                    .map_err(|_| {
                        OrbitError::Execution(format!(
                            "pilot-admission verdict `{answer_id}` could not be recorded"
                        ))
                    })?;
                let comment = format!(
                    "{}\nAnswered decision request {} via {via}.",
                    record.comment(),
                    request.id
                );
                self.update_task_as_human(
                    task_id,
                    TaskUpdateParams {
                        comment: Some(comment),
                        ..Default::default()
                    },
                    actor_label.to_string(),
                )?;
                Ok(DecisionAnswerEffects::default())
            }
            DecisionGate::AgentRequest => {
                let task = self.get_task(task_id)?;
                if !self.is_human_crew(task.crew.as_deref()) {
                    return Err(OrbitError::decision_refused(
                        DecisionRefusalCode::AnswerNotApplicable,
                        format!(
                            "task {task_id} is no longer assigned to a human crew, so its decision cannot complete it; nothing was applied and the request stays open"
                        ),
                    ));
                }
                let consequence = request
                    .answer(answer_id)
                    .map(|answer| format!("Consequence: {}", answer.consequence))
                    .unwrap_or_default();
                let comment = decision_comment(request, answer_id, chosen, via, note, &consequence);
                self.update_task_as_human(
                    task_id,
                    TaskUpdateParams {
                        comment: Some(comment),
                        status: Some(TaskStatus::Done),
                        ..Default::default()
                    },
                    actor_label.to_string(),
                )?;
                Ok(DecisionAnswerEffects::default())
            }
            DecisionGate::ProposedApproval | DecisionGate::ReviewApproval => {
                let comment = decision_comment(request, answer_id, chosen, via, note, "");
                match answer_id {
                    "approve" => {
                        if request.gate == DecisionGate::ProposedApproval {
                            self.ensure_proposal_admissible(task_id)?;
                        }
                        let (_, effects) = self.approve_task_guarded_deferring_effects(
                            task_id,
                            note.map(str::to_string),
                            Some(comment),
                            is_application_consent_actor(actor_label),
                        )?;
                        Ok(DecisionAnswerEffects {
                            deferred_approval: Some(effects),
                            ..Default::default()
                        })
                    }
                    "reject" => {
                        let reason = note.map(str::to_string).unwrap_or_else(|| {
                            format!("rejected via decision request {}", request.id)
                        });
                        self.reject_task(task_id, reason, Some(comment))?;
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
                crate::app::port::TaskResident(self).apply_resident_authority_decision_answer(
                    request,
                    answer_id,
                    actor_label,
                )?;
                Ok(DecisionAnswerEffects::default())
            }
            DecisionGate::PluginRequest => Ok(DecisionAnswerEffects {
                plugin_apply: Some(self.admit_plugin_apply(
                    request,
                    answer_id,
                    note,
                    actor_label,
                    via,
                )?),
                ..Default::default()
            }),
            DecisionGate::ScriptGrant => {
                self.answer_script_grant_decision(request, answer_id, actor_label, via)?;
                Ok(DecisionAnswerEffects::default())
            }
        }
    }

    /// Phase 1 of a plugin request's apply step, under the task lock: the
    /// plugin must still be installed, enabled here and in this workspace,
    /// and its apply tool still allowed at the manifest digest the request
    /// recorded (§12.5). Any of those failing refuses `plugin_unavailable`
    /// and writes nothing, so the request stays open.
    fn admit_plugin_apply(
        &self,
        request: &DecisionRequest,
        answer_id: &str,
        note: Option<&str>,
        actor_label: &str,
        via: &str,
    ) -> Result<PluginApplyCall, OrbitError> {
        let unavailable = |why: &str| {
            OrbitError::decision_refused(
                DecisionRefusalCode::PluginUnavailable,
                format!(
                    "decision request `{}` cannot be applied: {why}; nothing was applied and the request stays open",
                    request.id
                ),
            )
        };
        let Some(apply) = request.plugin_apply.as_deref() else {
            return Err(OrbitError::decision_refused(
                DecisionRefusalCode::AnswerNotApplicable,
                format!(
                    "decision request `{}` names no apply tool; nothing was applied",
                    request.id
                ),
            ));
        };
        let installed = self
            .stores()
            .host_store()
            .read()?
            .plugin()
            .get(&apply.plugin)?
            .filter(|row| row.enabled)
            .ok_or_else(|| unavailable("its plugin is not installed and enabled on this host"))?;
        if installed.manifest_digest != apply.manifest_digest {
            return Err(unavailable(
                "its plugin's installed manifest changed since the request was raised",
            ));
        }
        if !self.plugin_load().is_active(&apply.plugin)
            || !crate::app::port::TaskPluginApply(self)
                .plugin_enabled_in_workspace(&apply.plugin)?
            || !self.tool_registry().is_active(&apply.tool)
        {
            return Err(unavailable("its plugin is not enabled in this workspace"));
        }
        let allowlist = ApplyToolAllowlist::new(&self.global_root(), self.stores().host_store());
        allowlist
            .verify_installed(&installed, &apply.tool)
            .and_then(|()| allowlist.require_allowed(&apply.tool, &apply.manifest_digest))
            .map_err(|_| {
                unavailable(
                    "its apply tool is not allowed on this host at the manifest digest the request recorded",
                )
            })?;
        let mut input = apply.input.clone();
        let Some(fields) = input.as_object_mut() else {
            return Err(unavailable("its pinned apply input is not a JSON object"));
        };
        fields.insert(
            "decision".to_string(),
            json!({
                "request_id": request.id,
                "answer": answer_id,
                "revision": apply.revision,
                "answered_by": actor_label,
                "via": via,
                "note": note,
            }),
        );
        let pinned = serde_json::to_vec(&apply.input)
            .map_err(|error| OrbitError::Execution(format!("serialize apply input: {error}")))?;
        Ok(PluginApplyCall {
            task_id: request.task_id.clone(),
            request_id: request.id.clone(),
            tool: apply.tool.clone(),
            input,
            record: DecisionApplyRecord {
                tool: apply.tool.clone(),
                input_sha256: sha256_hex(&pinned),
                revision: apply.revision.clone(),
                state: DecisionApplyState::Pending,
                // No backend runs a call past this ceiling, so a pending
                // apply older than it plus the grace never finished.
                timeout_ms: Some(orbit_tools::plugin::PLUGIN_TIMEOUT_CEILING_MS),
                writer_pid: Some(std::process::id()),
                code: None,
                summary: None,
                finished_at: None,
            },
            decision: DecisionApplyProvenance {
                request_id: request.id.clone(),
                answered_by: actor_label.to_string(),
                via: via.to_string(),
            },
        })
    }

    /// Phase 2, with the task lock released: run the apply tool once and
    /// append its `decision_applied` outcome; a timed-out call records
    /// `unknown`. Returns whether an outcome was recorded. The answer stands
    /// either way, and nothing retries it.
    fn run_plugin_decision_apply(&self, call: PluginApplyCall) -> bool {
        let PluginApplyCall {
            task_id,
            request_id,
            tool,
            input,
            decision,
            ..
        } = call;
        let result =
            crate::app::port::TaskPluginApply(self).run_decision_apply_tool(&tool, input, decision);
        let (outcome, code, summary) = match result {
            Ok(output) => (
                DecisionApplyOutcome::Applied,
                None,
                output.get("summary").and_then(Value::as_str).map(one_line),
            ),
            // A timed-out call cannot say whether its effect happened. The
            // outcome is recorded so every later read, in any process, sees
            // `unknown` at once; nothing retries it.
            Err(error) if error.is_timeout() => {
                tracing::warn!(
                    request = %request_id,
                    tool = %tool,
                    "decision apply tool timed out; its outcome is unknown and is not retried"
                );
                (
                    DecisionApplyOutcome::Unknown,
                    Some(error.wire_code().to_string()),
                    Some("the apply call timed out; its effect is unknown".to_string()),
                )
            }
            Err(error) => (
                DecisionApplyOutcome::Failed,
                Some(error.wire_code().to_string()),
                Some(one_line(&redact_sensitive_env_text(&error.to_string()))),
            ),
        };
        let finished_at = chrono::Utc::now();
        let applied = DecisionApplied {
            request_id: request_id.clone(),
            outcome,
            code,
            summary,
            finished_at,
        };
        let entry = TaskHistoryEntry::new(finished_at, SYSTEM_ACTOR_LABEL, DECISION_APPLIED_EVENT)
            .with_note(serde_json::to_string(&applied).ok())
            .with_operation_id(Some(request_id.clone()));
        let written = self
            .stores()
            .tasks()
            .with_task_write_lock(&task_id, &mut || {
                self.stores().task_records().update(
                    &task_id,
                    TaskRecordUpdateParams {
                        actor: SYSTEM_ACTOR_LABEL.to_string(),
                        append_history: vec![entry.clone()],
                        ..Default::default()
                    },
                )?;
                Ok(())
            });
        if let Err(error) = written {
            tracing::warn!(
                request = %request_id,
                "could not record the decision apply outcome: {error}"
            );
            return false;
        }
        true
    }
}

/// `text` on one line, at most [`APPLY_SUMMARY_MAX_CHARS`] characters.
fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(APPLY_SUMMARY_MAX_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}
