use orbit_types::workflow::{
    FinalRecoveryCheckpointOutcome, FinalRecoveryDecision, FinalRecoveryError, JobRunState,
    PipelineState,
};

use super::types;
use crate::activity_job::job_executor::*;
use crate::executor::automation::vcs::PUBLISHED_REPLAY_STEPS;
use crate::executor::automation::vcs::git::git_output;

const FINAL_RECOVERY_CORRECTION_INSTRUCTION: &str = "\
Contract correction

An earlier invocation of this same final recovery already inspected the failure \
and finished any repair work, then returned a reply the engine's strict parser \
refused. `input.contract_correction` gives `field` (the offending field or \
`decision`), `refusal` (what is wrong), and `refused_value` (the bounded reply \
that was refused).

Your worktree edits, friction records and any `repair_evidence` from a `resume` \
reply stand: do not inspect, edit, validate or file anything again. Return \
exactly one Orbit response envelope whose `result` is the complete corrected \
decision, limited to `input.decisions` when listed, with `\"fault\"` and \
`\"fault_evidence\"` beside its fields and no unknown fields:
- {\"decision\": \"resume\", \"step_id\": \"<a step id from allowed_resume_step_ids>\", \"rationale\": \"...\", \"fault\": \"...\", \"fault_evidence\": \"...\"}
- {\"decision\": \"complete_no_diff\", \"evidence_commit\": \"<sha on base_ref>\", \"rationale\": \"...\", \"fault\": \"...\", \"fault_evidence\": \"...\"}
- {\"decision\": \"reject\", \"reason\": \"...\", \"evidence\": \"...\", \"fault\": \"...\", \"fault_evidence\": \"...\"}
- {\"decision\": \"archive\", \"reason\": \"...\", \"fault\": \"...\", \"fault_evidence\": \"...\"}
- {\"decision\": \"requeue\", \"reason\": \"...\", \"after\": \"<optional: base_green, task: <id>, or provider: <name>>\", \"fault\": \"...\", \"fault_evidence\": \"...\"}
- {\"decision\": \"escalate\", \"diagnosis\": \"...\", \"human_action\": \"<the one next step>\", \"act\": \"<reversible or authority>\", \"summary\": \"<optional>\", \"fault\": \"...\", \"fault_evidence\": \"...\"}
- {\"decision\": \"decide\", \"summary\": \"...\", \"options\": [{\"summary\": \"...\", \"consequence\": \"...\", \"rewrite\": {\"description\": \"...\", \"acceptance_criteria\": [\"...\"]}, \"action\": {\"kind\": \"requeue\"}}], \"recommended\": 1, \"fault\": \"...\", \"fault_evidence\": \"...\"}
- {\"decision\": \"resume_run\", \"run_id\": \"<the blocking run>\", \"reason\": \"...\", \"fault\": \"...\", \"fault_evidence\": \"...\"}
- {\"decision\": \"rerun_ci\", \"head_sha\": \"<the head the failed checks ran on>\", \"reason\": \"...\", \"fault\": \"...\", \"fault_evidence\": \"...\"}
- {\"decision\": \"friction_reported\", \"friction_id\": \"<existing id>\" or \"friction_title\" and \"friction_body\", \"human_action\": \"...\", \"act\": \"<reversible or authority>\", \"summary\": \"<optional>\", \"fault\": \"...\", \"fault_evidence\": \"...\"}

Valid `fault` values: `implementer`, `specification`, `review`, `infrastructure`, `orbit`, `external`, `unknown`.

If your previous `resume` reply carried `repair_evidence` and you still return \
`resume`, you do not need to repeat it unless you are replacing it; never attach \
`repair_evidence` to any other decision. You are asked once; a reply still \
malformed afterwards escalates with both errors.";

/// What a dispatched final recovery answered.
pub(super) struct RecoveryDispatch {
    /// The agent's own answer ([`decision_payload`]).
    pub(super) payload: Value,
    /// The dispatched spec's resolved model [ORB-16768].
    pub(super) model: Option<String>,
    /// The provider observed running the judge, never the agent's claim.
    pub(super) judge: Option<String>,
    /// The resume's `repair_evidence`, held until the engine admits the resume
    /// step and any repair commit ([`persist_repair_evidence`]).
    pub(super) repair_evidence: Option<Value>,
    /// Present when the first reply failed the strict parser and the single
    /// contract-correction turn also failed or stayed malformed:
    /// `(first_error, correction_error, had_repair_evidence)`.
    pub(super) malformed_after_correction: Option<(String, String, bool)>,
}

struct CorrectionState {
    model: Option<String>,
    judge: Option<String>,
    payload: Value,
    repair_evidence: Option<Value>,
    first_error: FinalRecoveryError,
}

/// Dispatch the activity under its configured crew.
pub(super) fn dispatch_final_recovery(
    ctx: &ExecCtx<'_>,
    step: &JobV2Step,
    activity: &ResolvedRecoveryActivity,
    input: &Value,
) -> Result<RecoveryDispatch, String> {
    let mut spec = crew_overridden_recovery_spec(activity, ctx, input)
        .map_err(|error| format!("crew: {error}"))?
        .unwrap_or_else(|| activity.spec.clone());
    let recovery_model = match &spec {
        ActivityV2Spec::AgentLoop(agent) => agent.model.clone(),
        ActivityV2Spec::Deterministic(_) => None,
    };
    if let ActivityV2Spec::AgentLoop(agent) = &mut spec {
        agent.instruction.push_str(&format!(
            "\n\nFor this failure, resume only from one of these step ids. The first \
             admission step and later steps are excluded.\nAllowed resume step ids: {}",
            input["allowed_resume_step_ids"]
        ));
    }
    let dispatch = dispatch_v2_activity_without_run_id_injection(V2DispatchInput {
        activity_name: &activity.name,
        spec: &spec,
        fs_profile: step_fs_profile(step),
        input: input.clone(),
        audit: ctx.audit.clone(),
        run_id: &ctx.run_id,
        host: Some(ctx.host),
    })
    .map_err(|error| error.to_string())?;
    persist_dispatch_invocation(ctx, &activity.name, input, &dispatch);
    if !dispatch.success {
        return Err(dispatch
            .message
            .unwrap_or_else(|| "the activity reported failure without a diagnostic".to_string()));
    }
    let judge = dispatch
        .output
        .get("provider")
        .and_then(Value::as_str)
        .map(str::to_string);
    let (payload, repair_evidence) = split_repair_evidence(&dispatch.output);
    if repair_evidence.is_some()
        && payload
            .get("decision")
            .and_then(Value::as_str)
            .is_some_and(|decision| decision != "resume")
    {
        return Err("evidence handoff requires a repair resume decision".into());
    }
    let first_error = match FinalRecoveryDecision::parse_attributed(&payload) {
        Ok((decision, _fault)) => {
            // Only a well-formed, fault-attributed resume may carry evidence. The
            // write itself waits for admission: a resume the engine refuses must
            // not replace the task's summary or attach artifacts.
            if repair_evidence.is_some()
                && !matches!(decision, FinalRecoveryDecision::Resume { .. })
            {
                return Err("evidence handoff requires a repair resume decision".into());
            }
            return Ok(RecoveryDispatch {
                payload,
                model: recovery_model,
                judge,
                repair_evidence,
                malformed_after_correction: None,
            });
        }
        Err(error) => error,
    };
    if !matches!(spec, ActivityV2Spec::AgentLoop(_)) || input.get(CONTRACT_CORRECTION_KEY).is_some()
    {
        return if repair_evidence.is_some() {
            Err(format!("invalid final recovery decision: {first_error}"))
        } else {
            Ok(RecoveryDispatch {
                payload,
                model: recovery_model,
                judge,
                repair_evidence: None,
                malformed_after_correction: None,
            })
        };
    }
    if let Some(state) = ctx.terminal_run_state().ok().flatten() {
        return Err(format!(
            "run '{}' became terminal ({state:?}) before contract correction",
            ctx.run_id
        ));
    }
    let repair_evidence = if payload.get("decision").and_then(Value::as_str) == Some("resume") {
        repair_evidence
    } else {
        None
    };
    request_contract_correction(
        ctx,
        step,
        activity,
        &spec,
        input,
        CorrectionState {
            model: recovery_model,
            judge,
            payload,
            repair_evidence,
            first_error,
        },
    )
}

fn request_contract_correction(
    ctx: &ExecCtx<'_>,
    step: &JobV2Step,
    activity: &ResolvedRecoveryActivity,
    spec: &ActivityV2Spec,
    input: &Value,
    state: CorrectionState,
) -> Result<RecoveryDispatch, String> {
    let CorrectionState {
        model: recovery_model,
        judge,
        payload,
        repair_evidence,
        first_error,
    } = state;
    let field =
        orbit_common::security::redaction::redact_all(&refused_decision_field(&first_error));
    let first_error_text = bounded_refusal_text(&ctx.run_id, &first_error.to_string());
    let refusal = bounded_refusal_text(
        &ctx.run_id,
        &format!("invalid final recovery decision: {first_error}"),
    );
    emit_job_event_lossy(
        &ctx.audit,
        ctx.task_id(),
        V2AuditEventKind::StepContractCorrection {
            step_id: activity.name.clone(),
            field: field.clone(),
            refusal: refusal.clone(),
            outcome: "requested".to_string(),
        },
    );
    let refused_value = bounded_refused_value(&ctx.run_id, &field, &payload);
    let mut corrected_input = input.clone();
    if let Some(object) = corrected_input.as_object_mut() {
        object.insert(
            CONTRACT_CORRECTION_KEY.to_string(),
            serde_json::json!({
                "field": field,
                "refusal": refusal,
                "refused_value": refused_value,
            }),
        );
    }
    let correction_spec = final_recovery_correction_spec(spec, input);
    let corrected_dispatch = match dispatch_v2_activity_without_run_id_injection(V2DispatchInput {
        activity_name: &activity.name,
        spec: &correction_spec,
        fs_profile: step_fs_profile(step),
        input: corrected_input.clone(),
        audit: ctx.audit.clone(),
        run_id: &ctx.run_id,
        host: Some(ctx.host),
    }) {
        Ok(outcome) => outcome,
        Err(error) => {
            let correction_error = bounded_refusal_text(&ctx.run_id, &error.to_string());
            return Ok(RecoveryDispatch {
                payload,
                model: recovery_model,
                judge,
                repair_evidence: None,
                malformed_after_correction: Some((
                    first_error_text,
                    format!("correction dispatch failed: {correction_error}"),
                    repair_evidence.is_some(),
                )),
            });
        }
    };
    persist_dispatch_invocation(ctx, &activity.name, &corrected_input, &corrected_dispatch);
    let corrected_judge = corrected_dispatch
        .output
        .get("provider")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or(judge);
    if !corrected_dispatch.success {
        let correction_error = bounded_refusal_text(
            &ctx.run_id,
            corrected_dispatch
                .message
                .as_deref()
                .unwrap_or("the activity reported failure without a diagnostic"),
        );
        return Ok(RecoveryDispatch {
            payload,
            model: recovery_model,
            judge: corrected_judge,
            repair_evidence: None,
            malformed_after_correction: Some((
                first_error_text,
                format!("correction failed: {correction_error}"),
                repair_evidence.is_some(),
            )),
        });
    }
    let (corrected_payload, corrected_evidence) = split_repair_evidence(&corrected_dispatch.output);
    match FinalRecoveryDecision::parse_attributed(&corrected_payload) {
        Ok((decision, _fault)) => {
            if corrected_evidence.is_some()
                && !matches!(decision, FinalRecoveryDecision::Resume { .. })
            {
                return Ok(RecoveryDispatch {
                    payload: corrected_payload,
                    model: recovery_model,
                    judge: corrected_judge,
                    repair_evidence: None,
                    malformed_after_correction: Some((
                        first_error_text,
                        "evidence handoff requires a repair resume decision".to_string(),
                        true,
                    )),
                });
            }
            let repair_evidence = if matches!(decision, FinalRecoveryDecision::Resume { .. }) {
                corrected_evidence.or(repair_evidence)
            } else {
                None
            };
            Ok(RecoveryDispatch {
                payload: corrected_payload,
                model: recovery_model,
                judge: corrected_judge,
                repair_evidence,
                malformed_after_correction: None,
            })
        }
        Err(second_error) => {
            let second_error_text = bounded_refusal_text(&ctx.run_id, &second_error.to_string());
            Ok(RecoveryDispatch {
                payload: corrected_payload,
                model: recovery_model,
                judge: corrected_judge,
                repair_evidence: None,
                malformed_after_correction: Some((
                    first_error_text,
                    second_error_text,
                    repair_evidence.is_some() || corrected_evidence.is_some(),
                )),
            })
        }
    }
}

fn final_recovery_correction_spec(spec: &ActivityV2Spec, input: &Value) -> ActivityV2Spec {
    let mut correction_spec = spec.clone();
    if let ActivityV2Spec::AgentLoop(agent) = &mut correction_spec {
        agent.instruction = format!(
            "{FINAL_RECOVERY_CORRECTION_INSTRUCTION}\n\nAllowed resume step ids: {}",
            input["allowed_resume_step_ids"]
        );
        agent.steering_instruction = None;
        agent.steering_guidance = false;
        agent.fleet_notices = orbit_types::workflow::activity_job::FleetNoticeGuidance::None;
        agent.notice_instruction = None;
        agent.notice_posting_instruction = None;
        agent.provider_denial_guidance = false;
    }
    correction_spec
}

fn split_repair_evidence(output: &Value) -> (Value, Option<Value>) {
    let mut payload = decision_payload(output);
    let repair_evidence = payload
        .as_object_mut()
        .and_then(|object| object.remove("repair_evidence"));
    (payload, repair_evidence)
}

fn refused_decision_field(error: &FinalRecoveryError) -> String {
    match error {
        FinalRecoveryError::EmptyField { field } | FinalRecoveryError::FieldTooLong { field } => {
            (*field).to_string()
        }
        FinalRecoveryError::EvidenceCommit { .. } => "evidence_commit".to_string(),
        FinalRecoveryError::Malformed { reason } => {
            for prefix in ["missing field `", "unknown field `", "`"] {
                if let Some(rest) = reason.strip_prefix(prefix)
                    && let Some((field, _)) = rest.split_once('`')
                    && !field.is_empty()
                    && field.len() <= 64
                    && field
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                {
                    return field.to_string();
                }
            }
            "decision".to_string()
        }
    }
}

fn bounded_refusal_text(run_id: &str, text: &str) -> String {
    bounded_recovery_text(
        "refusal",
        run_id,
        &redacted_recovery_diagnostic(&orbit_common::security::redaction::redact_all(text)),
        CONTRACT_CORRECTION_AUDIT_BYTES,
    )
}

fn bounded_refused_value(run_id: &str, field: &str, value: &Value) -> Value {
    let value = orbit_common::security::redaction::redact_all_json_with_keys(value.clone());
    let text = value.to_string();
    if text.len() > CONTRACT_CORRECTION_VALUE_BYTES {
        Value::String(bounded_recovery_text(
            field,
            run_id,
            &text,
            CONTRACT_CORRECTION_VALUE_BYTES,
        ))
    } else {
        value
    }
}

/// Hand a resume's `repair_evidence` to the host for the admitted task. The
/// caller runs this only after the resume's step and any repair commit have
/// passed their gates, and before the decision is recorded: the host writes
/// evidence only to a recovery that is still undecided.
pub(super) fn persist_repair_evidence(
    ctx: &ExecCtx<'_>,
    task: &str,
    workspace: &str,
    evidence: &Value,
) -> Result<(), String> {
    ctx.host
        .persist_final_recovery_evidence(
            &ctx.run_id,
            task,
            std::path::Path::new(workspace),
            evidence,
        )
        .map_err(|error| format!("persist final recovery evidence: {error}"))
}

/// The agent's own answer inside an activity output.
///
/// An agent activity's output is its envelope `result` merged with Orbit's
/// invocation metadata, and `response_result_fields` names the agent's keys.
/// The decision contract refuses unknown fields, so only those keys are
/// parsed; an output without the list (a deterministic activity) is the
/// answer as it stands.
pub(super) fn decision_payload(output: &Value) -> Value {
    let (Some(fields), Some(object)) = (
        output
            .get("response_result_fields")
            .and_then(Value::as_array),
        output.as_object(),
    ) else {
        return output.clone();
    };
    Value::Object(
        fields
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|key| {
                object
                    .get(key)
                    .map(|value| (key.to_string(), value.clone()))
            })
            .collect(),
    )
}

/// Keep a `resume` when it names the failed step or an earlier step of its
/// phase. A later step downgrades to the failed step, preserving the intent
/// to continue without skipping the failed contract. Missing and admission
/// steps still become `escalate`.
///
/// Phases are top-level steps — the executor's checkpoint and resume unit —
/// so a step nested in a block resumes by naming its block. The job's first
/// step admits the run's tasks and creates its worktree; it is a phase of its
/// own, never rerun to repair a later failure.
pub(super) fn admit_resume_step(
    job: &JobV2,
    failed_index: usize,
    decision: FinalRecoveryDecision,
) -> (FinalRecoveryDecision, Option<usize>, Option<String>) {
    let FinalRecoveryDecision::Resume { step_id, rationale } = &decision else {
        return (decision, None, None);
    };
    let step_id = step_id.trim();
    let target = job.steps.iter().position(|step| step.id == step_id);
    match target {
        Some(index) if (1..=failed_index).contains(&index) => (decision, Some(index), None),
        Some(index) if index > failed_index => {
            let failed = &job.steps[failed_index].id;
            let downgrade = format!(
                "downgraded resume from `{step_id}` to failed step `{failed}` to rerun its contract"
            );
            (
                FinalRecoveryDecision::Resume {
                    step_id: failed.clone(),
                    rationale: rationale.clone(),
                },
                Some(failed_index),
                Some(downgrade),
            )
        }
        _ => {
            let failed = &job.steps[failed_index].id;
            (
                FinalRecoveryDecision::Escalate {
                    act: Some(orbit_types::workflow::FinalRecoveryAct::Reversible),
                    diagnosis: format!(
                        "final recovery asked to resume from `{step_id}`, which is neither the \
                         failed step `{failed}` nor an earlier step of its phase. Repair the \
                         worktree and resume the run from `{failed}` or an earlier step after \
                         the first, or move the task by hand."
                    ),
                    human_action: orbit_types::workflow::LOOK_AT_THE_RUN.to_string(),
                    summary: Some(
                        "The run failed, and Orbit found no step from which it can go on."
                            .to_string(),
                    ),
                },
                None,
                None,
            )
        }
    }
}

/// An interrupted final-recovery replay with retained publication history
/// must start at the admitted phase. A replay that checkpointed the way
/// through publication to completion can continue using those checkpoints.
pub(in crate::activity_job::job_executor) fn final_recovery_replay_from(
    job: &JobV2,
    state: &PipelineState,
) -> Option<usize> {
    let checkpoint = state.final_recovery.as_ref()?;
    if checkpoint.repair_commit.is_some() {
        return None;
    }
    let context = checkpoint.resume_context.as_ref()?;
    let from = job
        .steps
        .iter()
        .position(|step| step.id == context.step_id)?;
    let retained_history = PUBLISHED_REPLAY_STEPS.iter().all(|(id, _)| {
        state.pipeline.get(*id).is_some_and(|output| {
            state.step_outputs.iter().any(|(index, recorded)| {
                recorded == output && state.step_states.get(index) == Some(&JobRunState::Success)
            })
        })
    });
    let reached_completion = checkpoint.outcome == Some(FinalRecoveryCheckpointOutcome::Resume)
        && implementation_replay_reached_completion(job, state, from);
    (retained_history && !reached_completion).then_some(from)
}

fn implementation_replay_reached_completion(
    job: &JobV2,
    state: &PipelineState,
    from: usize,
) -> bool {
    // This phase lost its checkpoint when recovery was admitted. Its new
    // success proves the replay started, so the cursor is from the replay
    // rather than the pass that admitted it.
    if PUBLISHED_REPLAY_STEPS
        .iter()
        .any(|(id, _)| *id == job.steps[from].id)
    {
        return false;
    }
    let frontier = job
        .steps
        .iter()
        .enumerate()
        .take(state.next_step_index as usize)
        .take_while(|(index, _)| {
            state.step_states.get(&(*index as u32)) == Some(&JobRunState::Success)
        })
        .count();
    let publication = |id: &str, action: &str| {
        job.steps[..frontier]
            .iter()
            .enumerate()
            .skip(from + 1)
            .find(|(index, step)| {
                let index = *index as u32;
                step.id == id
                    && step.deterministic_action() == Some(action)
                    && !state.skipped_steps.contains(&index)
                    && state.step_output(index).is_some_and(|output| {
                        !output.is_null() && state.pipeline.get(id) == Some(output)
                    })
            })
            .map(|(index, _)| index)
    };
    let (Some(push), Some(open)) = (
        publication("push", "git_push"),
        publication("pr_open", "pr_open"),
    ) else {
        return false;
    };
    // The completion round itself may be absent after a failure or rewind.
    // Its normal head, task and review guards still authenticate the seeded
    // publication before any completion mutation.
    push < open
        && job
            .steps
            .iter()
            .take(frontier + 1)
            .skip(open + 1)
            .any(|step| step.deterministic_action() == Some("pr_complete"))
}

/// Keep only a complete, exact host publication chain. Incomplete or foreign
/// history gets no continuation and still meets the immutable setup guard.
pub(super) fn preserved_publication_steps(
    job: &JobV2,
    ctx: &ExecCtx<'_>,
    task: &str,
    worktree: &types::RunWorktree,
) -> Vec<u32> {
    use crate::executor::automation::vcs::published_candidate_matches;
    let Some(state) = ctx.host.read_run_state(&ctx.run_id).ok().flatten() else {
        return Vec::new();
    };
    let root = std::path::Path::new(&worktree.workspace_path);
    let Some(pin) = &worktree.base_sha else {
        return Vec::new();
    };
    let Ok(head) = git_output(
        &ctx.host.run_settings().execution.delivery,
        root,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    ) else {
        return Vec::new();
    };
    if !published_candidate_matches(
        &ctx.host.run_settings().execution.delivery,
        &state,
        &ctx.run_id,
        task,
        root,
        pin,
        &head,
    )
    .unwrap_or(false)
    {
        return Vec::new();
    }
    PUBLISHED_REPLAY_STEPS
        .into_iter()
        .map(|(id, action)| {
            let (index, step) = job
                .steps
                .iter()
                .enumerate()
                .find(|(_, step)| step.id == id)?;
            if step.deterministic_action() != Some(action)
                || state.step_output(index as u32) != state.pipeline.get(id)
                || state.step_states.get(&(index as u32))
                    != Some(&orbit_types::workflow::JobRunState::Success)
            {
                return None;
            }
            Some(index as u32)
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}
