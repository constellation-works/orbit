use orbit_types::workflow::{AGENT_IMPLEMENT_ACTIVITY, IMPLEMENT_ONE_STEP_ID};

use super::reviewer::ReviewerInvocation;
use super::*;
use crate::context::dispatch_contract::DECLARED_FAILURE_EVIDENCE_KEY;
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle};
use crate::executor::automation::vcs::check_named_base_ci_tests;

/// Run-input keys the executor owns and hands every nested target of the
/// step they belong to unchanged: a final-recovery `resume`'s context and a
/// steering round's.
const ENGINE_CONTEXT_KEYS: [&str; 2] = ["final_recovery_resume", STEERING_ROUND_KEY];

/// Input key of the one correction dispatch of an implementer whose response
/// failed only the output contract.
const CONTRACT_CORRECTION_KEY: &str = "contract_correction";

/// Output key naming the declared failure of a reviewer whose report the
/// host admitted to settlement as evidence-only [ORB-25667].
const REVIEWER_DECLARED_FAILURE_KEY: &str = "reviewer_declared_failure";

/// Longest refusal text an audit event carries.
const CONTRACT_CORRECTION_AUDIT_BYTES: usize = 1_024;

/// Longest refused value the correction input quotes back.
const CONTRACT_CORRECTION_VALUE_BYTES: usize = 4_096;

/// One dispatch of the step's activity.
struct Dispatched {
    outcome: crate::activity_job::dispatcher::DispatchOutcome,
    timed_out: bool,
    /// The dispatch was the reviewer of an admitted attempt.
    reviewer: bool,
}

/// A completed contract correction. Either way its invocation was spent, so
/// the caller persists it exactly once.
enum ContractCorrection {
    /// A successful response: its fields overlay the original's.
    Accepted {
        outcome: crate::activity_job::dispatcher::DispatchOutcome,
        input: Value,
    },
    /// A response that is not successful: the original refusal stands.
    Refused {
        outcome: crate::activity_job::dispatcher::DispatchOutcome,
        input: Value,
    },
}

pub(super) fn run_target(
    step: &JobV2Step,
    t: &TargetStep,
    ctx: &ExecCtx<'_>,
) -> Result<StepOutcome, DispatchError> {
    // Scoped so the shared step snapshot is released before this step's own
    // output is recorded, letting `record_pipeline` write in place.
    let mut rendered_input = {
        let tctx = ctx.template_ctx();
        // Recovery's rationale and refused output are opaque data. An
        // inherited input must not render template tokens inside that data;
        // the engine-owned context is inserted unchanged after rendering.
        // A steering round's context is engine-owned the same way.
        let mut inherited_input = ctx.input.clone();
        if let Some(input) = inherited_input.as_object_mut() {
            for key in ENGINE_CONTEXT_KEYS {
                input.remove(key);
            }
        }
        render_input(
            t.default_input.as_ref(),
            &inherited_input,
            &tctx,
            t.input_schema_json.as_ref(),
        )?
    };
    for key in ENGINE_CONTEXT_KEYS {
        if let Some(context) = ctx.input.get(key)
            && let Some(input) = rendered_input.as_object_mut()
        {
            input.insert(key.to_string(), context.clone());
        }
    }
    // A rendered activity `crew` or `crew_config_key` selects an assignment;
    // otherwise dispatch inherits the run's resolved crew.
    let crew_override = crew_overridden_spec(t, ctx, &rendered_input)?;
    // Swap in the crew-resolved clone when the host has a configuration layer;
    // isolated hosts may retain inline values.
    let dispatched_spec_storage = crew_override
        .as_ref()
        .map(|spec| ActivityV2Spec::AgentLoop(spec.clone()));
    let dispatched_spec = dispatched_spec_storage.as_ref().unwrap_or(&t.spec);
    let Some(mut dispatched) = dispatch_once(step, t, ctx, dispatched_spec, &rendered_input)?
    else {
        return Err(DispatchError::DeterministicActionRefused {
            action: step.id.clone(),
            message: "review_minutes_exhausted: the candidate's review already spent its \
                      review.minutes; no reviewer is started"
                .to_string(),
        });
    };
    let mut dispatched_input = rendered_input;
    // [ORB-14616] A reviewer whose report settlement would refuse only for
    // its shape is asked once, in the same attempt, to correct the report
    // before the verdict settles. With no minutes left for that, settlement
    // judges the report as it stands.
    if dispatched.reviewer
        && !dispatched.timed_out
        && dispatched.outcome.success
        && let Some(correction) = report_correction(ctx, &dispatched_input)
    {
        ctx.ensure_run_not_terminal()?;
        let mut corrected_input = dispatched_input.clone();
        if let Some(object) = corrected_input.as_object_mut() {
            object.insert("report_correction".to_string(), Value::String(correction));
        }
        let corrected = dispatch_once(step, t, ctx, dispatched_spec, &corrected_input);
        if !matches!(corrected, Ok(None)) {
            persist_dispatch_invocation(ctx, &step.id, &dispatched_input, &dispatched.outcome);
        }
        if let Some(corrected) = corrected? {
            dispatched = corrected;
            dispatched_input = corrected_input;
        }
    }
    // [ORB-24143] An implementer whose only defect is the shape of an output
    // field is asked once, in the same attempt, for a corrected envelope
    // instead of failing into step recovery, final recovery and a fresh
    // implementation.
    let mut refused_correction = None;
    if !dispatched.reviewer
        && matches!(dispatched_spec, ActivityV2Spec::AgentLoop(_))
        && is_implementer_step(step, t)
    {
        ctx.ensure_run_not_terminal()?;
        if let Some(correction) = correct_implementer_contract(
            step,
            t,
            ctx,
            dispatched_spec,
            &dispatched_input,
            &dispatched.outcome,
        ) {
            match correction {
                ContractCorrection::Accepted { outcome, input } => {
                    persist_dispatch_invocation(
                        ctx,
                        &step.id,
                        &dispatched_input,
                        &dispatched.outcome,
                    );
                    dispatched.outcome = outcome;
                    dispatched_input = input;
                }
                ContractCorrection::Refused { outcome, input } => {
                    refused_correction = Some((input, outcome));
                }
            }
        }
    }
    let Dispatched {
        outcome: mut dispatch,
        timed_out,
        reviewer,
    } = dispatched;
    persist_dispatch_invocation(ctx, &step.id, &dispatched_input, &dispatch);
    // [ORB-24154] A correction that completed without a successful response
    // still spent its invocation. It is persisted once, after the original's,
    // while the original refusal stays the step outcome.
    if let Some((input, outcome)) = &refused_correction {
        persist_dispatch_invocation(ctx, &step.id, input, outcome);
    }
    if timed_out {
        record_pipeline(ctx, &step.id, dispatch.output.clone());
        return Err(DispatchError::ReviewGateRefused {
            action: step.id.clone(),
            refusal: orbit_types::workflow::ReviewGateRefusal::TimeoutIncomplete,
            message: "review_timeout_incomplete: reviewer exceeded its wall clock; partial report retained for continuation".into(),
        });
    }
    if reviewer {
        hold_failed_reviewer_for_evidence(ctx, &dispatched_input, &mut dispatch);
    }
    let (success, message) = apply_implementer_blocker(
        step,
        t,
        dispatch.success,
        dispatch.message.take(),
        dispatch.failure_code.as_ref(),
        &dispatch.output,
    );
    let (success, message) =
        reject_malformed_implementer_output(step, t, success, message, &dispatch.output);
    let (success, message) = accept_implementer_deferral(
        step,
        t,
        ctx,
        &dispatched_input,
        success,
        message,
        &mut dispatch,
    );
    let (success, message) = accept_implementer_owed_criteria(
        step,
        t,
        ctx,
        &dispatched_input,
        success,
        message,
        &mut dispatch,
    );
    let (success, message) = record_implementer_unmet_criteria(
        step,
        t,
        ctx,
        &dispatched_input,
        success,
        message,
        &mut dispatch,
    );
    // Response envelopes belong to provider invocations. A deterministic
    // target already returns its structured output directly and can implement
    // a custom delivery activity without the provider's stdout contract.
    let (success, message) = if success
        && matches!(dispatched_spec, ActivityV2Spec::AgentLoop(_))
        && is_implementer_step(step, t)
    {
        match crate::executor::automation::vcs::require_implementer_no_diff_artifacts(
            ctx.host,
            &dispatched_input,
            &dispatch.output,
        ) {
            Ok(()) => (success, message),
            Err(error) => {
                let diagnostic = format!("response_envelope_error: {error}");
                if let Some(output) = dispatch.output.as_object_mut() {
                    output.insert(
                        "response_envelope_error".to_string(),
                        Value::String(diagnostic.clone()),
                    );
                }
                (false, Some(diagnostic))
            }
        }
    } else {
        (success, message)
    };
    // Latest allowlisted diagnostics live only in `resumed_diagnostics`. A
    // conflict in this execution already replaced both keys there, including
    // an explicit empty list. Final recovery clears the pipeline entry, so
    // reading it here would restore the seed from the incomplete checkpoint.
    // A success output that already carries a key keeps it; a missing key is
    // filled from the map. Other failed fields never enter this map.
    if let Some(output) = dispatch.output.as_object_mut() {
        let diagnostics = ctx
            .resumed_diagnostics
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(diagnostics) = diagnostics.get(&step.id) {
            for key in CONFLICT_DIAGNOSTIC_KEYS {
                if let Some(value) = diagnostics.get(key) {
                    output
                        .entry(key.to_string())
                        .or_insert_with(|| value.clone());
                }
            }
        }
    }
    if success
        && t.activity_name.as_deref() == Some(AGENT_IMPLEMENT_ACTIVITY)
        && let ActivityV2Spec::AgentLoop(spec) = dispatched_spec
        && let Some(task_id) = dispatched_input["task_id"].as_str()
    {
        pr_evidence::remember(ctx, task_id, spec, dispatch.implementer_session);
    }
    record_pipeline(ctx, &step.id, dispatch.output.clone());
    Ok(StepOutcome {
        success,
        output: dispatch.output,
        message,
        failure_code: dispatch.failure_code,
    })
}

/// Dispatch the step's activity once. A reviewer's start and end are
/// reported around it, and its wall clock is the deadline the review's
/// remaining minutes allow; `None` when those minutes are already spent, so no
/// reviewer is started.
fn dispatch_once(
    step: &JobV2Step,
    t: &TargetStep,
    ctx: &ExecCtx<'_>,
    spec: &ActivityV2Spec,
    input: &Value,
) -> Result<Option<Dispatched>, DispatchError> {
    let mut reviewer = ReviewerInvocation::start(ctx, t, input);
    if let Some(reviewer) = reviewer.take_if(|reviewer| reviewer.exhausted()) {
        reviewer.finish(ctx, false);
        return Ok(None);
    }
    // Events keep the step id; policy and broker identity use the catalog
    // activity the step targets (a step `review` runs `agent_review_repair`).
    let followup = |request| pr_evidence::ask_implementer(ctx, request);
    let dispatch = dispatch_v2_target_activity(
        V2DispatchInput {
            activity_name: &step.id,
            spec,
            fs_profile: t.fs_profile.as_deref(),
            input: input.clone(),
            audit: ctx.audit.clone(),
            run_id: &ctx.run_id,
            host: Some(ctx.host),
        },
        t.activity_name.as_deref(),
        reviewer
            .as_ref()
            .and_then(|reviewer| reviewer.wall_clock_timeout_seconds()),
        (t.activity_name.as_deref() == Some("pr_open")).then_some(&followup),
    );
    if let Err(DispatchError::LocalShellFailed { output, .. }) = &dispatch {
        record_pipeline(ctx, &step.id, output.as_ref().clone());
        if let Err(error) = ctx
            .host
            .checkpoint_step_diagnostic(&ctx.run_id, &step.id, output)
        {
            ctx.audit
                .note_telemetry_failure("step_diagnostic", Some(&step.id), &error);
        }
    }
    if let Err(DispatchError::RecoverableVcsConflict(conflict)) = &dispatch {
        let diagnostic = serde_json::json!({
            "conflicting_paths": conflict.conflicting_paths,
            "conflicting_files": conflict.conflicting_files,
        });
        record_pipeline(ctx, &step.id, diagnostic.clone());
        // Both keys, including empty lists. The pipeline copy above is what
        // final recovery forgets; this map is what the success checkpoint reads.
        record_conflict_diagnostics(ctx, &step.id, &diagnostic);
        if let Err(error) = ctx
            .host
            .checkpoint_step_diagnostic(&ctx.run_id, &step.id, &diagnostic)
        {
            ctx.audit
                .note_telemetry_failure("step_diagnostic", Some(&step.id), &error);
        }
    }
    let is_reviewer = reviewer.is_some();
    let timed_out = is_reviewer
        && dispatch.as_ref().is_ok_and(|outcome| {
            outcome.output.get("timed_out").and_then(Value::as_bool) == Some(true)
        });
    if let Some(reviewer) = reviewer {
        reviewer.finish(ctx, timed_out);
    }
    Ok(Some(Dispatched {
        outcome: dispatch?,
        timed_out,
        reviewer: is_reviewer,
    }))
}

/// The defect the host finds in the report of the reviewer that just
/// returned, when the reviewer can still correct it [ORB-14616]. A failed
/// check is logged and leaves the report to settlement.
fn report_correction(ctx: &ExecCtx<'_, impl ReviewGate + ?Sized>, input: &Value) -> Option<String> {
    let request = review_report_request(ctx, input)?;
    ctx.host
        .review_report_correction(&request)
        .unwrap_or_else(|error| {
            tracing::warn!(
                target: "orbit.engine.job_executor",
                run_id = %request.run_id,
                attempt_id = %request.attempt_id,
                error = %error,
                "could not check the reviewer's report before settlement"
            );
            None
        })
}

/// The host's question about the report of the reviewer `input` dispatched;
/// `None` when the input names no admitted attempt.
fn review_report_request(
    ctx: &ExecCtx<'_, impl ?Sized>,
    input: &Value,
) -> Option<crate::context::ReviewReportCorrectionRequest> {
    let field = |key: &str| {
        input
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    };
    Some(crate::context::ReviewReportCorrectionRequest {
        run_id: ctx.run_id.clone(),
        lineage_key: field("lineage_key")?,
        attempt_id: field("attempt_id")?,
        task_ids: input
            .get("task_ids")
            .and_then(Value::as_array)?
            .iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect(),
        workspace_path: field("workspace_path")?.into(),
    })
}

/// [ORB-25667] A reviewer whose envelope declared failure (`status:
/// "failed"`, exit 0) because a required check could not run on its host
/// still leaves its report behind. When the host finds that report a valid
/// incomplete verdict whose only gap is the external checks it names
/// ([`crate::ReviewGate::review_report_evidence_hold`]), the step succeeds so the
/// gate's settlement runs: it authenticates the report, commits the
/// reviewer's repairs and decides the evidence hold as for any report.
/// Anything else — a timeout, a reserved or typed code, no or a mismatched
/// report, a reject, an open finding, a gap beyond the named checks, or a
/// host that cannot judge — keeps the declared failure.
fn hold_failed_reviewer_for_evidence(
    ctx: &ExecCtx<'_, impl ReviewGate + ?Sized>,
    input: &Value,
    dispatch: &mut crate::activity_job::dispatcher::DispatchOutcome,
) {
    if dispatch.success {
        return;
    }
    let Some(orbit_types::workflow::StepFailureCode::Other(code)) = dispatch.failure_code.as_ref()
    else {
        return;
    };
    if orbit_types::workflow::is_reserved_declared_failure_code(code.trim()) {
        return;
    }
    // Only a declared `status: "failed"` envelope records this evidence.
    let Some(message) = dispatch
        .output
        .get(DECLARED_FAILURE_EVIDENCE_KEY)
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return;
    };
    let Some(request) = review_report_request(ctx, input) else {
        return;
    };
    let evidence = match ctx.host.review_report_evidence_hold(&request) {
        Ok(Some(evidence)) => evidence,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(
                target: "orbit.engine.job_executor",
                run_id = %request.run_id,
                attempt_id = %request.attempt_id,
                error = %error,
                "could not judge a failed reviewer's report for an evidence hold"
            );
            return;
        }
    };
    let declared = serde_json::json!({
        "code": code,
        "message": message,
        "named_evidence": evidence,
    });
    if !dispatch.output.is_object() {
        dispatch.output = Value::Object(serde_json::Map::new());
    }
    if let Some(output) = dispatch.output.as_object_mut() {
        output.insert(REVIEWER_DECLARED_FAILURE_KEY.to_string(), declared);
    }
    tracing::info!(
        target: "orbit.engine.job_executor",
        run_id = %request.run_id,
        attempt_id = %request.attempt_id,
        code = %code,
        "a failed reviewer left an evidence-only report; settlement decides the hold"
    );
    dispatch.success = true;
    dispatch.message = None;
    dispatch.failure_code = None;
}

/// Fail an implementer step whose output fields break the declared shape.
///
/// The engine does not enforce `output_schema_json`, and the claim handoff
/// would otherwise be the first to reject the field, after the candidate is
/// committed, pushed and opened. Failing here keeps those side effects from
/// running. An agent-loop implementer got one correction turn before this
/// point ([`correct_implementer_contract`]); the step's retry and recovery
/// handle a response still malformed after it.
fn reject_malformed_implementer_output(
    step: &JobV2Step,
    target: &TargetStep,
    success: bool,
    message: Option<String>,
    output: &Value,
) -> (bool, Option<String>) {
    if !success || !is_implementer_step(step, target) {
        return (success, message);
    }
    match implementer_contract_refusal(output) {
        Some((_, refusal)) => (false, Some(refusal)),
        None => (success, message),
    }
}

/// The output field an implementer's response breaks the declared shape of,
/// with the refusal text the step fails with.
fn implementer_contract_refusal(output: &Value) -> Option<(&'static str, String)> {
    let marker = orbit_types::workflow::CONTRACT_REFUSAL_MARKER;
    if let Some(defect) = orbit_types::workflow::unfiled_findings_shape_error(output) {
        return Some((
            "unfiled_findings",
            format!(
                "{marker}: {defect}. Return `unfiled_findings` \
                 as `[{{\"title\": ..., \"description\": ...}}]`."
            ),
        ));
    }
    if let Err(defect) = orbit_types::workflow::implementer_regression_from(output) {
        return Some((
            "regression_from",
            format!(
                "{marker}: {defect}. Return `regression_from` as `[\"<culprit task ID>\"]` \
                 when a culprit relation is filed."
            ),
        ));
    }
    if let Some((field, defect)) = claimed_artifact_array_shape_error(output) {
        return Some((
            field,
            format!(
                "{marker}: {defect}. Return `{field}` as `[{{\"path\": ..., \"source_path\": ...}}]`."
            ),
        ));
    }
    if let Err(defect) = orbit_types::workflow::UnmetCriterion::from_output(output) {
        return Some(unmet_criteria_refusal(&defect));
    }
    if let Err(defect) = orbit_types::workflow::OwedCriterion::from_output(output) {
        return Some((
            orbit_types::workflow::OWED_CRITERIA_FIELD,
            format!(
                "{marker}: {defect}. Return `owed_criteria` as `[{{\"criterion\": N, \
                 \"host\": ..., \"command\": ..., \"target\": ...}}]`."
            ),
        ));
    }
    None
}

fn unmet_criteria_refusal(defect: &str) -> (&'static str, String) {
    let marker = orbit_types::workflow::CONTRACT_REFUSAL_MARKER;
    (
        orbit_types::workflow::UNMET_CRITERIA_FIELD,
        format!(
            "{marker}: {defect}. Return `unmet_criteria` as `[{{\"criterion\": N, \
             \"status\": \"unmet\"|\"partial\", \"reason\": ...}}]`."
        ),
    )
}

/// The refusal of a base CI test the task's acceptance criteria do not name,
/// which a correction can fix like a shape defect. An unreadable task asks for
/// no correction: recording the list reports that failure.
fn base_ci_test_refusal(
    ctx: &ExecCtx<'_>,
    input: &Value,
    output: &Value,
) -> Option<(&'static str, String)> {
    let unmet = orbit_types::workflow::UnmetCriterion::from_output(output).ok()?;
    check_named_base_ci_tests(ctx.host, input, &unmet)
        .ok()?
        .err()
        .map(|defect| unmet_criteria_refusal(&defect))
}

/// Ask an agent-loop implementer once to correct a successful response that
/// fails only the output contract [ORB-24143]. The same activity is dispatched
/// again with `contract_correction` (the refused field, the refusal and the
/// refused value); the activity's instruction tells it that its side effects
/// are done and only the envelope is wanted, and the engine repeats nothing.
///
/// Returns `None` when no correction applies or its dispatch yields no outcome.
/// Otherwise the completed correction is returned for the caller to persist
/// [ORB-24154]: an accepted one's corrected response has its fields overlaid
/// on the original's, so an envelope that restates only the corrected field
/// keeps the rest; a refused one leaves the original response to meet the
/// ordinary refusal. A blocker, a failure and a timeout are never corrected.
fn correct_implementer_contract(
    step: &JobV2Step,
    t: &TargetStep,
    ctx: &ExecCtx<'_>,
    spec: &ActivityV2Spec,
    input: &Value,
    first: &crate::activity_job::dispatcher::DispatchOutcome,
) -> Option<ContractCorrection> {
    if !first.success
        || input.get(CONTRACT_CORRECTION_KEY).is_some()
        || orbit_types::workflow::agent_blocker_from_output(&first.output).is_some()
    {
        return None;
    }
    let (field, refusal) = implementer_contract_refusal(&first.output)
        .or_else(|| base_ci_test_refusal(ctx, input, &first.output))?;
    emit_job_event_lossy(
        &ctx.audit,
        ctx.task_id(),
        V2AuditEventKind::StepContractCorrection {
            step_id: step.id.clone(),
            field: field.to_string(),
            refusal: bounded_recovery_text(
                "refusal",
                &ctx.run_id,
                &refusal,
                CONTRACT_CORRECTION_AUDIT_BYTES,
            ),
            outcome: "requested".to_string(),
        },
    );
    let refused_value = first.output.get(field).cloned().unwrap_or(Value::Null);
    let refused_text = refused_value.to_string();
    let refused_value = if refused_text.len() > CONTRACT_CORRECTION_VALUE_BYTES {
        Value::String(bounded_recovery_text(
            field,
            &ctx.run_id,
            &refused_text,
            CONTRACT_CORRECTION_VALUE_BYTES,
        ))
    } else {
        refused_value
    };
    let mut corrected_input = input.clone();
    corrected_input.as_object_mut()?.insert(
        CONTRACT_CORRECTION_KEY.to_string(),
        serde_json::json!({
            "field": field,
            "refusal": refusal,
            "refused_value": refused_value,
        }),
    );
    let mut corrected = match dispatch_once(step, t, ctx, spec, &corrected_input) {
        Ok(Some(corrected)) => corrected.outcome,
        Ok(None) => return None,
        Err(error) => {
            tracing::warn!(
                target: "orbit.engine.job_executor",
                run_id = %ctx.run_id,
                step_id = %step.id,
                error = %error,
                "the contract correction dispatch failed; the original response is refused"
            );
            return None;
        }
    };
    if !corrected.success {
        return Some(ContractCorrection::Refused {
            outcome: corrected,
            input: corrected_input,
        });
    }
    let mut merged = first.output.clone();
    if let (Some(merged), Some(overlay)) = (merged.as_object_mut(), corrected.output.as_object()) {
        for (key, value) in overlay {
            merged.insert(key.clone(), value.clone());
        }
        corrected.output = Value::Object(merged.clone());
    }
    Some(ContractCorrection::Accepted {
        outcome: corrected,
        input: corrected_input,
    })
}

/// Return the first malformed claimed artifact array or reserved path,
/// preserving omitted and `null` fields for artifact-free and non-claimed
/// implementations.
fn claimed_artifact_array_shape_error(output: &Value) -> Option<(&'static str, String)> {
    for field in ["task_artifacts", "no_diff_artifacts"] {
        let Some(artifacts) = output.get(field).filter(|value| !value.is_null()) else {
            continue;
        };
        let Some(entries) = artifacts.as_array() else {
            return Some((field, format!("`{field}` must be an array")));
        };
        for (index, entry) in entries.iter().enumerate() {
            let valid = entry.as_object().is_some_and(|object| {
                object.len() == 2
                    && object.get("path").is_some_and(Value::is_string)
                    && object.get("source_path").is_some_and(Value::is_string)
            });
            if !valid {
                return Some((
                    field,
                    format!(
                        "`{field}[{index}]` must be an object with exactly string `path` and `source_path` fields"
                    ),
                ));
            }
            let path = entry.get("path").and_then(Value::as_str)?;
            let canonical_path = orbit_types::task::canonical_artifact_path(path).ok();
            if let Some(path) = canonical_path
                && orbit_types::workflow::is_reserved_review_artifact(&path)
            {
                return Some((
                    field,
                    format!(
                        "`{field}[{index}]` path '{path}' is in the reserved review- namespace; rename the artifact to a non-reserved path"
                    ),
                ));
            }
        }
    }
    None
}

/// Derive an implementer step's deferred sandbox validation from the gate
/// summary it names and Orbit's own probes in its lane, failing the step
/// unless it is the sanctioned case: only deferral notices, of sandboxes the
/// lane refuses [ORB-15287] [ORB-15516] [ORB-15692]. The
/// derived record replaces the handoff in the step's output, and an owner run
/// keeps it for the native replay before delivery. Like malformed findings,
/// it fails here, before anything is committed.
fn accept_implementer_deferral(
    step: &JobV2Step,
    target: &TargetStep,
    ctx: &ExecCtx<'_, impl Dispatch + HostEnvironment + ReviewGate + RunLifecycle + ?Sized>,
    input: &Value,
    success: bool,
    message: Option<String>,
    dispatch: &mut crate::activity_job::dispatcher::DispatchOutcome,
) -> (bool, Option<String>) {
    if !success || !is_implementer_step(step, target) {
        return (success, message);
    }
    let lane = crate::executor::automation::vcs::ImplementerLane {
        provider: dispatch
            .invocation
            .as_ref()
            .map(|invocation| invocation.provider.as_str()),
        fs_profile: target.fs_profile.as_deref(),
    };
    match crate::executor::automation::vcs::accept_implementer_deferral(
        ctx.host,
        &ctx.run_id,
        input,
        &dispatch.output,
        &lane,
    ) {
        Ok(Some(record)) => {
            if let (Some(output), Ok(record)) = (
                dispatch.output.as_object_mut(),
                serde_json::to_value(record),
            ) {
                output.insert("deferred_sandbox_validation".to_string(), record);
            }
            (success, message)
        }
        Ok(None) => (success, message),
        Err(refusal) => (false, Some(refusal)),
    }
}

/// Admit an implementer step's criteria owed after deploy against the task
/// pilot's post-deploy finding, failing the step for any criterion the pilot
/// did not type. The admitted list replaces the field in the step's output.
/// Like a refused deferral, it fails here, before anything is committed.
fn accept_implementer_owed_criteria(
    step: &JobV2Step,
    target: &TargetStep,
    ctx: &ExecCtx<'_, impl HostEnvironment + ?Sized>,
    input: &Value,
    success: bool,
    message: Option<String>,
    dispatch: &mut crate::activity_job::dispatcher::DispatchOutcome,
) -> (bool, Option<String>) {
    if !success || !is_implementer_step(step, target) {
        return (success, message);
    }
    match crate::executor::automation::vcs::accept_implementer_owed_criteria(
        ctx.host,
        &ctx.run_id,
        input,
        &dispatch.output,
    ) {
        Ok(Some(owed)) => {
            if let (Some(output), Ok(owed)) =
                (dispatch.output.as_object_mut(), serde_json::to_value(owed))
            {
                output.insert(orbit_types::workflow::OWED_CRITERIA_FIELD.to_string(), owed);
            }
            (success, message)
        }
        Ok(None) => (success, message),
        Err(refusal) => (false, Some(refusal)),
    }
}

/// Record an implementer step's unmet or partly met acceptance criteria as
/// the task's current report, which keeps a completion-authorized run from
/// moving the task to `done`. A list the host cannot accept or record fails
/// the step here, before anything is committed.
fn record_implementer_unmet_criteria(
    step: &JobV2Step,
    target: &TargetStep,
    ctx: &ExecCtx<'_, impl RunLifecycle + ?Sized>,
    input: &Value,
    success: bool,
    message: Option<String>,
    dispatch: &mut crate::activity_job::dispatcher::DispatchOutcome,
) -> (bool, Option<String>) {
    if !success || !is_implementer_step(step, target) {
        return (success, message);
    }
    match crate::executor::automation::vcs::record_implementer_unmet_criteria(
        ctx.host,
        &ctx.run_id,
        input,
        &dispatch.output,
    ) {
        Ok(Some(unmet)) => {
            if let (Some(output), Ok(unmet)) =
                (dispatch.output.as_object_mut(), serde_json::to_value(unmet))
            {
                output.insert(
                    orbit_types::workflow::UNMET_CRITERIA_FIELD.to_string(),
                    unmet,
                );
            }
            (success, message)
        }
        Ok(None) => (success, message),
        Err(refusal) => (false, Some(refusal)),
    }
}

/// Turn a well-formed `blocker` on an implementer step into
/// [`TASK_BLOCKED_BY_AGENT_ERROR_CODE`](orbit_types::workflow::TASK_BLOCKED_BY_AGENT_ERROR_CODE).
///
/// Detection is here, before retry and recovery see the outcome. A malformed
/// blocker stays the dispatch's own outcome. The step id is `implement_one`
/// in the shipped pipelines; `activity_name` covers a resolved
/// `agent_implement` target whose id differs.
///
/// A blocker of the [upgrade-pending](orbit_types::workflow::AgentBlockerClass::UpgradePending)
/// class fails any agent step, a reviewer's too, under
/// [`UPGRADE_PENDING_ERROR_CODE`](orbit_types::workflow::UPGRADE_PENDING_ERROR_CODE):
/// every `orbit` command the agent runs is refused until the upgrade
/// settles, so nothing the step reports can be trusted.
fn apply_implementer_blocker(
    step: &JobV2Step,
    target: &TargetStep,
    success: bool,
    message: Option<String>,
    failure_code: Option<&orbit_types::workflow::StepFailureCode>,
    output: &Value,
) -> (bool, Option<String>) {
    if let Some(blocker) = orbit_types::workflow::agent_blocker_from_output(output) {
        let upgrade = blocker.class() == orbit_types::workflow::AgentBlockerClass::UpgradePending;
        if !upgrade && !is_implementer_step(step, target) {
            return (success, message);
        }
        return (false, Some(blocker.step_failure_message()));
    }
    // A declared-failed envelope (`status: "failed"`, exit 0) that names a
    // task-level stop in its `error.code` is the same stop in another shape:
    // normalize it here, before retry and recovery see the outcome. Reserved
    // codes, transient/provider codes and `implementation_incomplete` keep
    // their existing outcomes inside `agent_blocker_from_declared_failure`;
    // a malformed declaration (no typed code, a bad token, no evidence, or a
    // timeout envelope) stays an ordinary failure.
    if success || !is_implementer_step(step, target) {
        return (success, message);
    }
    let Some(code) = failure_code else {
        return (success, message);
    };
    let Some(evidence) = output
        .get(DECLARED_FAILURE_EVIDENCE_KEY)
        .and_then(Value::as_str)
    else {
        return (success, message);
    };
    let Some(blocker) =
        orbit_types::workflow::agent_blocker_from_declared_failure(code.as_str(), evidence)
    else {
        return (success, message);
    };
    (false, Some(blocker.step_failure_message()))
}

fn is_implementer_step(step: &JobV2Step, target: &TargetStep) -> bool {
    step.id == IMPLEMENT_ONE_STEP_ID
        || target.activity_name.as_deref() == Some(AGENT_IMPLEMENT_ACTIVITY)
}

/// Persist the invocation trace for a dispatched step.
///
/// [ORB-10367] **Non-fatal by contract.** This is telemetry: a failed write
/// (schema drift, a locked or unwritable database, a full disk) must never
/// discard agent work that already completed. The failure is logged loudly
/// and surfaced on the run record as `telemetry.persist_failed`; the step's
/// success stays decided solely by its own work.
pub(super) fn persist_dispatch_invocation(
    ctx: &ExecCtx<'_, impl Recovery + ?Sized>,
    step_id: &str,
    input: &Value,
    dispatch: &crate::activity_job::dispatcher::DispatchOutcome,
) {
    let Some(invocation) = dispatch.invocation.as_ref() else {
        return;
    };

    if let Err(error) = ctx
        .host
        .persist_invocation_trace(&ctx.run_id, step_id, input, invocation)
    {
        ctx.audit
            .note_telemetry_failure("invocation_trace", Some(step_id), &error);
    }
}

/// Build a crew-overridden clone of an [`AgentLoopSpec`]. An explicit rendered
/// `crew` or `crew_config_key` selects the activity crew; otherwise the run
/// input supplies the resolved fallback crew.
pub(super) fn crew_overridden_spec(
    t: &TargetStep,
    ctx: &ExecCtx<'_, impl Recovery + ?Sized>,
    rendered_input: &Value,
) -> Result<Option<AgentLoopSpec>, DispatchError> {
    let ActivityV2Spec::AgentLoop(inline_spec) = &t.spec else {
        return Ok(None);
    };
    // Crew selection precedes dispatch. A stateful pool draw needs the same
    // executing identity here that dispatch supplies when `run_id` names a
    // different, originating run (such as a failed follower claim).
    let rendered_input =
        crate::activity_job::dispatcher::inject_run_id(rendered_input, &ctx.run_id);
    let Some(resolved) = resolve_crew_settings(ctx.host, inline_spec, &rendered_input, &ctx.input)?
    else {
        return Ok(None);
    };
    let mut spec = inline_spec.clone();
    apply_resolved_settings(&mut spec, &resolved);
    Ok(Some(spec))
}
