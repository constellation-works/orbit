//! Held resident writes (`consensus_call` decision requests): holding listed
//! calls, enforcing `undo`, matching exact-call approvals, running once on the
//! action ledger, lapsing on timeout/binding/mandate-end, and refusing
//! `in_doubt` retries.

use chrono::Utc;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_common::protocol::tool_input::{TOOL_INPUT_CONSENSUS_KEY, optional_string_list_alias};
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_config::{ConfigRoots, load_effective_config};
use orbit_types::identity::is_automation_actor;
use orbit_types::task::{
    CONSENSUS_CALL_APPROVE, CONSENSUS_CALL_DECLINE, DecisionBinding, DecisionGate, DecisionRequest,
    DecisionRequestState, TaskHistoryEntry, decision_requests_from_history,
};
use orbit_types::workflow::{
    ConsensusCallBindings, ConsensusCallRequest, ConsensusCallRoute, ConsensusCallState,
    ConsensusList, ConsensusReaderRoute, ConsensusSettingBinding, RESIDENT_ACTION_EVENT,
    RESIDENT_TAG, ResidentActionConsensus, ResidentActionPhase, ResidentActionRow,
    ResidentAuthority, ResidentCycleGrant, resident_control_ended,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use super::guard::{
    ResidentActionTicket, ResidentCall, ResidentCallAdmission, action_rows,
    append_resident_action_row, input_digest, refuse_scalar_field_projection, refused, subject_of,
};
use super::resident_mandate_ended;
use crate::OrbitRuntime;
use crate::app::task;
use crate::app::task::{TaskRecordUpdateParams, TaskRecords};
use crate::runtime::workspace::catalog::WorkspaceScope;

/// The `raised_by` mechanism recorded on a `consensus_call` decision request.
const CONSENSUS_CALL_MECHANISM: &str = "consensus_call";

/// Keys admitted inside a call's top-level `consensus` envelope.
const ALLOWED_CONSENSUS_KEYS: &[&str] =
    &["reason", "evidence", "evidence_ids", "undo", "re_request"];

/// Parsed `consensus` wrapper for raising a held call request.
struct ParsedConsensusInput {
    reason: String,
    evidence: Vec<String>,
    undo: String,
}

/// Runtime-bound consensus-hold operations on a mandate's home workspace.
pub(super) struct ConsensusHold<'a>(pub(super) &'a OrbitRuntime);

impl ConsensusHold<'_> {
    /// Admit, replay, refuse or hold a resident write classified into
    /// `leader_approval`, `quorum_approval` or `operator_only`.
    pub(super) fn admit_held_call(
        &self,
        task_id: &str,
        grant: &ResidentCycleGrant,
        call: ResidentCall<'_>,
        target: ConsensusHold<'_>,
        cross_workspace: bool,
        consensus: ResidentActionConsensus,
    ) -> Result<ResidentCallAdmission, OrbitError> {
        let rt = self.0;
        let ResidentCall {
            tool,
            input,
            consensus_input,
        } = call;
        let digest = input_digest(tool, input);
        let mut outcome: Option<ResidentCallAdmission> = None;
        rt.stores().tasks().with_task_write_lock(task_id, &mut || {
            let task = task::get_task(rt, task_id)?;
            let history = task::get_task_history(rt, task_id)?;
            let now = Utc::now();
            let mut requests = decision_requests_from_history(&task, &history, None, now);
            self.refresh_setting_bindings(&mut requests)?;

            let existing = requests.iter().rfind(|request| {
                request.gate == DecisionGate::ConsensusCall
                    && request.consensus_call.as_deref().is_some_and(|call| {
                        call.operation == tool
                            && call.input_digest == digest
                            && call.mandate_id == task_id
                    })
            });

            if let Some(request) = existing
                && let Some(call) = request.consensus_call.as_deref()
            {
                match call.state {
                    ConsensusCallState::InDoubt => {
                        let action_key = call.action_key.as_deref().unwrap_or("unknown");
                        return Err(refused(
                            "consensus_in_doubt",
                            format!(
                                "consensus request `{}` started action `{action_key}` and never reported; \
                                 inspect the state before acting again; no new request was raised",
                                request.id
                            ),
                        ));
                    }
                    ConsensusCallState::Executed => {
                        let done =
                            latest_action_for_request(&history, &request.id).ok_or_else(|| {
                                OrbitError::Execution(format!(
                                    "executed consensus request `{}` has no recorded action row",
                                    request.id
                                ))
                            })?;
                        outcome = Some(ResidentCallAdmission::AlreadyDone(json!({
                            "resident_action": "already_done",
                            "key": done.key,
                            "ref": done.reference,
                            "subject": done.subject,
                            "request_id": request.id,
                        })));
                        return Ok(());
                    }
                    ConsensusCallState::Approved => {
                        refuse_scalar_field_projection(tool, input)?;
                        let rows = action_rows(&history, &grant.cycle);
                        if tool == TaskVerb::ResumeDelivery.tool_name()
                            && rows.iter().any(|row| row.tool == tool)
                        {
                            return Err(refused(
                                "resident_recovery_limit",
                                "this cycle already attempted delivery recovery",
                            ));
                        }
                        let next = rows.len() + 1;
                        let mut authorized = consensus.clone();
                        authorized.request_id = Some(request.id.clone());
                        let row = ResidentActionRow {
                            key: format!("resident:{task_id}:{}:{next}", grant.cycle),
                            cycle: grant.cycle.clone(),
                            tool: tool.to_string(),
                            input_digest: digest.clone(),
                            subject: subject_of(input),
                            phase: ResidentActionPhase::Started,
                            reference: None,
                            consensus: Some(authorized),
                        };
                        append_resident_action_row(rt, task_id, &row)?;
                        outcome = Some(ResidentCallAdmission::Ledgered(ResidentActionTicket::new(
                            cross_workspace.then(|| Box::new(rt.clone())),
                            task_id.to_string(),
                            row,
                            (tool == TaskVerb::Update.tool_name())
                                .then(|| Box::new(grant.clone())),
                        )));
                        return Ok(());
                    }
                    ConsensusCallState::Open | ConsensusCallState::ToOperator => {
                        return Err(refused(
                            "consensus_held",
                            format!(
                                "call `{tool}` is held under `{}` ({}); waiting on decision request `{}`",
                                call.route.list, call.route.decided_by, request.id
                            ),
                        ));
                    }
                    ConsensusCallState::Lapsed => {
                        let was_approved = request.resolution.as_ref().is_some_and(|resolution| {
                            resolution.answer_id == CONSENSUS_CALL_APPROVE
                        });
                        if was_approved && !wants_re_request(consensus_input)? {
                            let why = call.lapse_reason.as_deref().unwrap_or("approval lapsed");
                            return Err(refused(
                                "consensus_lapsed",
                                format!(
                                    "consensus approval `{}` lapsed ({why}); pass `consensus.re_request: true` \
                                     with `consensus.undo` to open a new request",
                                    request.id
                                ),
                            ));
                        }
                    }
                    ConsensusCallState::Declined => {
                        if !wants_re_request(consensus_input)? {
                            let by = request
                                .resolution
                                .as_ref()
                                .map_or("operator", |resolution| resolution.answered_by.as_str());
                            return Err(refused(
                                "consensus_declined",
                                format!(
                                    "consensus request `{}` was declined by {by}; pass `consensus.re_request: true` \
                                     with `consensus.undo` to ask again",
                                    request.id
                                ),
                            ));
                        }
                    }
                }
            }

            if resident_mandate_ended(task.status) || resident_control_ended(&history) {
                return Err(refused(
                    "consensus_lapsed",
                    format!(
                        "requesting mandate `{task_id}` has ended and cannot open a consensus request"
                    ),
                ));
            }

            let parsed = parse_consensus_request_input(consensus_input)?;
            let reason = ("consensus.reason", parsed.reason.as_str());
            let undo = ("consensus.undo", parsed.undo.as_str());
            super::BlindSeats(rt).check_text([reason, undo])?;
            let authority = ResidentAuthority::from_history(&history).map_err(|error| {
                OrbitError::Execution(format!(
                    "mandate {task_id} authority record is unreadable: {error}"
                ))
            })?;
            let setting = self.capture_setting_binding(tool, input, &target, cross_workspace)?;
            let (setting_key, setting_old_value) = match &setting {
                Some(bound) => (
                    Some(bound.key.clone()),
                    bound
                        .old_value
                        .as_ref()
                        .and_then(|value| serde_json::to_string(value).ok()),
                ),
                None => (None, None),
            };
            let binding = DecisionBinding::ConsensusCall {
                operation: tool.to_string(),
                input_digest: digest.clone(),
                authority_revision: authority.revision,
                setting_key,
                setting_old_value,
            };
            let summary = if parsed.reason.is_empty() {
                format!("Approve held resident call `{tool}` on {task_id}?")
            } else {
                format!(
                    "Approve held resident call `{tool}` on {task_id}? {}",
                    parsed.reason
                )
            };
            let filer = format!("resident:{task_id}");
            let reader = if consensus.list == ConsensusList::LeaderApproval {
                super::resident_mandate_from_artifact(rt, task_id)?.ok()
                    .and_then(|mandate| mandate.seat)
                    .map(|requester| ConsensusReaderRoute {
                        requester,
                        requester_family: super::ConsensusReader(rt).model_family(&grant.run_id),
                        shadow: rt.consensus_settings().shadow(),
                    })
            } else {
                None
            };
            let to_operator = reader.as_ref().is_none_or(|route| route.shadow);
            let leader_term = if reader.is_some() {
                super::ConsensusLeader(rt).live(now)?.map(|lease| lease.term)
            } else {
                None
            };
            let call_request = ConsensusCallRequest {
                operation: tool.to_string(),
                input: input.clone(),
                input_digest: digest.clone(),
                reason: parsed.reason,
                evidence: parsed.evidence,
                undo: parsed.undo,
                bindings: ConsensusCallBindings {
                    authority_revision: authority.revision,
                    setting,
                },
                route: ConsensusCallRoute {
                    list: consensus.list,
                    decided_by: consensus.decided_by.clone(),
                    leader_term,
                    to_operator,
                    reader,
                },
                verdicts: Vec::new(),
                mandate_id: task_id.to_string(),
                cycle: grant.cycle.clone(),
                state: if to_operator {
                    ConsensusCallState::ToOperator
                } else {
                    ConsensusCallState::Open
                },
                approval_expires_at: None,
                action_key: None,
                lapse_reason: None,
            };
            let request = DecisionRequest::new(
                task_id.to_string(),
                DecisionGate::ConsensusCall,
                DecisionGate::consensus_call_answers(),
                binding,
                CONSENSUS_CALL_MECHANISM.to_string(),
                now,
            )
            .with_summary(summary, None)
            .with_topic_and_filer(None, filer.clone())
            .with_category(&rt.workspace_id()?)
            .with_consensus_call(call_request);

            rt.stores().task_records().update(
                task_id,
                TaskRecordUpdateParams {
                    actor: filer.clone(),
                    append_history: vec![request.history_entry(&filer)],
                    ..Default::default()
                },
            )?;
            Err(refused(
                "consensus_held",
                format!(
                    "call `{tool}` is held under `{}` ({}); decision request `{}` opened",
                    consensus.list, consensus.decided_by, request.id
                ),
            ))
        })?;
        outcome.ok_or_else(|| {
            OrbitError::Execution(format!(
                "held resident call `{tool}` on {task_id} did not settle"
            ))
        })
    }

    /// Validate an operator's answer to a `consensus_call` decision request under
    /// the mandate task's write lock.
    pub(super) fn apply_answer(
        &self,
        request: &DecisionRequest,
        answer_id: &str,
        actor_label: &str,
    ) -> Result<(), OrbitError> {
        if is_automation_actor(actor_label) {
            return Err(OrbitError::decision_refused(
                DecisionRefusalCode::CallerNotAllowed,
                format!(
                    "a consensus_call decision is the operator's; `{actor_label}` is automation"
                ),
            ));
        }
        if !request.awaits_operator() {
            return Err(OrbitError::decision_refused(
                DecisionRefusalCode::AnswerNotApplicable,
                "this consensus request still waits on a reader",
            ));
        }
        self.validate_answer(request, answer_id)
    }

    /// Revalidate the operation binding under the requesting task's lock.
    pub(super) fn validate_answer(
        &self,
        request: &DecisionRequest,
        answer_id: &str,
    ) -> Result<(), OrbitError> {
        let rt = self.0;
        let not_applicable = |why: String| {
            OrbitError::decision_refused(
                DecisionRefusalCode::AnswerNotApplicable,
                format!("{why}; nothing was applied and the request stays open"),
            )
        };
        match answer_id {
            CONSENSUS_CALL_APPROVE | CONSENSUS_CALL_DECLINE => {}
            other => {
                return Err(OrbitError::decision_refused(
                    DecisionRefusalCode::AnswerNotAllowed,
                    format!("`{other}` is not a consensus_call answer; nothing was applied"),
                ));
            }
        }
        let call = request.consensus_call.as_deref().ok_or_else(|| {
            not_applicable(format!(
                "decision request `{}` carries no consensus_call payload",
                request.id
            ))
        })?;
        let DecisionBinding::ConsensusCall {
            authority_revision: bound_revision,
            ..
        } = request.binding
        else {
            return Err(not_applicable(format!(
                "decision request `{}` is not bound to a consensus_call",
                request.id
            )));
        };
        let task_id = request.task_id.as_str();
        let task = task::get_task(rt, task_id)?;
        if !task.tags.iter().any(|tag| tag == RESIDENT_TAG) {
            return Err(not_applicable(format!(
                "task {task_id} is no longer tagged `{RESIDENT_TAG}`"
            )));
        }
        let history = task::get_task_history(rt, task_id)?;
        if resident_mandate_ended(task.status) || resident_control_ended(&history) {
            return Err(OrbitError::decision_refused(
                DecisionRefusalCode::RequestSuperseded,
                format!(
                    "the requesting mandate {task_id} ended since decision request `{}` was raised; nothing was applied",
                    request.id
                ),
            ));
        }
        let authority = ResidentAuthority::from_history(&history).map_err(|error| {
            OrbitError::Execution(format!(
                "mandate {task_id} authority record is unreadable: {error}"
            ))
        })?;
        if authority.revision != bound_revision {
            return Err(OrbitError::decision_refused(
                DecisionRefusalCode::RequestSuperseded,
                format!(
                    "the authority changed since decision request `{}` was raised; nothing was applied",
                    request.id
                ),
            ));
        }
        if let Some(setting) = &call.bindings.setting
            && let Some(why) = self.setting_binding_lapse(setting)?
        {
            return Err(OrbitError::decision_refused(
                DecisionRefusalCode::RequestSuperseded,
                format!(
                    "{why} since decision request `{}` was raised; nothing was applied",
                    request.id
                ),
            ));
        }
        Ok(())
    }

    /// Re-check any live configuration setting bindings on `consensus_call`
    /// requests. A changed setting, or a bound workspace that no longer
    /// resolves, opens or reads its config, lapses an open or unused approved
    /// request, while leaving executed or in-doubt requests intact.
    pub(super) fn refresh_setting_bindings(
        &self,
        requests: &mut [DecisionRequest],
    ) -> Result<(), OrbitError> {
        for request in requests.iter_mut() {
            if request.gate != DecisionGate::ConsensusCall {
                continue;
            }
            let Some(call) = request.consensus_call.as_deref_mut() else {
                continue;
            };
            let Some(setting) = &call.bindings.setting else {
                continue;
            };
            if !matches!(
                call.state,
                ConsensusCallState::Open
                    | ConsensusCallState::ToOperator
                    | ConsensusCallState::Approved
            ) {
                continue;
            }
            if let Some(why) = self.setting_binding_lapse(setting)? {
                if request.state == DecisionRequestState::Open {
                    request.state = DecisionRequestState::Superseded;
                }
                call.state = ConsensusCallState::Lapsed;
                call.lapse_reason = Some(why);
            }
        }
        Ok(())
    }

    fn capture_setting_binding(
        &self,
        tool: &str,
        input: &Value,
        target: &ConsensusHold<'_>,
        cross_workspace: bool,
    ) -> Result<Option<ConsensusSettingBinding>, OrbitError> {
        if tool != "config.set" && tool != super::RESIDENT_CONFIG_SET_TOOL {
            return Ok(None);
        }
        let Some(key) = input
            .get("key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|key| !key.is_empty())
        else {
            return Ok(None);
        };
        let target = target.0;
        let roots = ConfigRoots::new(target.global_root(), target.shared_root());
        let effective = load_effective_config(target.env(), &roots)?;
        let old_value = effective.value_for(key).filter(|value| !value.is_null());
        Ok(Some(ConsensusSettingBinding {
            key: key.to_string(),
            old_value,
            workspace: if cross_workspace {
                Some(match target.workspace_runtime_binding() {
                    Some(binding) => binding.logical_workspace_id.clone(),
                    None => target.workspace_id()?,
                })
            } else {
                None
            },
        }))
    }

    /// The reason a setting binding no longer holds, or `None` while it does.
    /// A binding on another workspace reads that workspace's live config. A
    /// target that cannot be resolved, opened or read counts as unavailable,
    /// so the binding lapses instead of failing the caller.
    fn setting_binding_lapse(
        &self,
        setting: &ConsensusSettingBinding,
    ) -> Result<Option<String>, OrbitError> {
        let opened;
        let runtime = match &setting.workspace {
            None => self.0,
            Some(workspace) => match self.bound_workspace(workspace) {
                Ok(runtime) => {
                    opened = runtime;
                    &opened
                }
                Err(error) => {
                    tracing::warn!(
                        workspace = %workspace,
                        key = %setting.key,
                        error = %error,
                        "setting binding target workspace is unavailable"
                    );
                    return Ok(Some("setting workspace unavailable".into()));
                }
            },
        };
        let roots = ConfigRoots::new(runtime.global_root(), runtime.shared_root());
        let effective = match load_effective_config(runtime.env(), &roots) {
            Ok(effective) => effective,
            // The home workspace's own config is this runtime's to read, so
            // its error propagates. A bound workspace that opened but whose
            // live config cannot be read lapses, as one that cannot open does.
            Err(error) => match &setting.workspace {
                None => return Err(error),
                Some(workspace) => {
                    tracing::warn!(
                        workspace = %workspace,
                        key = %setting.key,
                        error = %error,
                        "setting binding target workspace config is unreadable"
                    );
                    return Ok(Some("setting workspace unavailable".into()));
                }
            },
        };
        let current = effective
            .value_for(&setting.key)
            .filter(|value| !value.is_null());
        Ok((current != setting.old_value).then(|| format!("setting `{}` changed", setting.key)))
    }

    /// Open the workspace that `workspace` selects, as the runtime that holds
    /// its live configuration.
    fn bound_workspace(&self, workspace: &str) -> Result<OrbitRuntime, OrbitError> {
        let catalog = self.0.workspace_catalog().ok_or_else(|| {
            OrbitError::Execution("missing workspace catalog for setting binding".into())
        })?;
        let targets =
            catalog.resolve_scope(&WorkspaceScope::Selectors(vec![workspace.to_string()]))?;
        let [target] = targets.as_slice() else {
            return Err(OrbitError::Execution(format!(
                "setting binding workspace `{workspace}` could not be resolved uniquely"
            )));
        };
        Ok(OrbitRuntime::from_kernel(catalog.open(target)?))
    }
}

/// Remove and return the top-level `consensus` wrapper from a tool call's
/// input object so operational digesting, classification and tool handlers see
/// only operational arguments.
pub(crate) fn take_consensus_input(input: &mut Value) -> Option<Value> {
    let removed = input.as_object_mut()?.remove(TOOL_INPUT_CONSENSUS_KEY)?;
    (!removed.is_null()).then_some(removed)
}

/// Whether the caller explicitly asked to open a fresh request after a prior
/// request for the same call lapsed or was declined.
fn wants_re_request(raw: Option<&Value>) -> Result<bool, OrbitError> {
    let Some(raw) = raw else {
        return Ok(false);
    };
    let Some(object) = raw.as_object() else {
        return Err(OrbitError::InvalidInput(
            "`consensus` must be a JSON object".into(),
        ));
    };
    match object.get("re_request") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(OrbitError::InvalidInput(
            "`consensus.re_request` must be a boolean".into(),
        )),
    }
}

/// Validate and parse the caller's `consensus` wrapper when raising a new
/// `consensus_call` request. `undo` is required and must be non-empty.
fn parse_consensus_request_input(raw: Option<&Value>) -> Result<ParsedConsensusInput, OrbitError> {
    let missing_undo = || {
        refused(
            "consensus_undo_required",
            "a held consensus call must include non-empty `consensus.undo` describing how to undo it, or stating that it cannot be undone",
        )
    };
    let Some(raw) = raw else {
        return Err(missing_undo());
    };
    let Some(object) = raw.as_object() else {
        return Err(OrbitError::InvalidInput(
            "`consensus` must be a JSON object".into(),
        ));
    };
    for key in object.keys() {
        if !ALLOWED_CONSENSUS_KEYS.contains(&key.as_str()) {
            return Err(OrbitError::InvalidInput(format!(
                "unknown field `consensus.{key}`; expected reason, evidence, undo or re_request"
            )));
        }
    }
    if object.contains_key("evidence") && object.contains_key("evidence_ids") {
        return Err(OrbitError::InvalidInput(
            "`consensus.evidence_ids` is an alias of `consensus.evidence`; set one or the other, not both"
                .into(),
        ));
    }
    let undo = match object.get("undo") {
        None | Some(Value::Null) => return Err(missing_undo()),
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Err(missing_undo());
            }
            trimmed.to_string()
        }
        Some(_) => {
            return Err(OrbitError::InvalidInput(
                "`consensus.undo` must be a string".into(),
            ));
        }
    };
    let reason = match object.get("reason") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.trim().to_string(),
        Some(_) => {
            return Err(OrbitError::InvalidInput(
                "`consensus.reason` must be a string".into(),
            ));
        }
    };
    let raw_evidence = if object.get("evidence").is_some_and(Value::is_null)
        || object.get("evidence_ids").is_some_and(Value::is_null)
    {
        Vec::new()
    } else {
        optional_string_list_alias(raw, &["evidence", "evidence_ids"])?.unwrap_or_default()
    };
    let mut evidence = Vec::with_capacity(raw_evidence.len());
    for item in raw_evidence {
        let trimmed = item.trim();
        if !trimmed.is_empty() && !evidence.iter().any(|seen| seen == trimmed) {
            evidence.push(trimmed.to_string());
        }
    }
    let _ = wants_re_request(Some(raw))?;
    Ok(ParsedConsensusInput {
        reason,
        evidence,
        undo,
    })
}

fn latest_action_for_request(
    history: &[TaskHistoryEntry],
    request_id: &str,
) -> Option<ResidentActionRow> {
    let mut by_key: BTreeMap<String, ResidentActionRow> = BTreeMap::new();
    for row in history
        .iter()
        .filter(|entry| entry.event == RESIDENT_ACTION_EVENT)
        .filter_map(|entry| serde_json::from_str::<ResidentActionRow>(entry.note.as_deref()?).ok())
    {
        by_key.insert(row.key.clone(), row);
    }
    by_key.into_values().find(|row| {
        row.consensus
            .as_ref()
            .and_then(|consensus| consensus.request_id.as_deref())
            == Some(request_id)
    })
}
