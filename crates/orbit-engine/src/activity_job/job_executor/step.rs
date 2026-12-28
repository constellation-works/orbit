use orbit_common::process::exponential_backoff_u64;

use super::recovery::handoff_error_code;
use super::*;

pub(super) fn run_step(step: &JobV2Step, ctx: &ExecCtx<'_>) -> Result<StepOutcome, DispatchError> {
    if step_skipped_by_when(step, ctx)? {
        return Ok(skipped_step_outcome());
    }
    // A nested step's error need not stop the job (an `any` or `quorum` join
    // may pass without it), so it is audited as raised, never as a run hold.
    run_audited_step(step, ctx, false, std::convert::identity)
}

/// What a step its `when:` skipped returns: a successful no-op with a null
/// output. It records no pipeline entry, so later templates see it absent.
pub(super) fn skipped_step_outcome() -> StepOutcome {
    StepOutcome {
        success: true,
        output: Value::Null,
        message: None,
        failure_code: None,
    }
}

/// Evaluate the step's `when:` once, before retry (a skipped step doesn't
/// retry). True when it is false: the skip is audited, and a skipped
/// auto-task step recorded, before returning.
pub(super) fn step_skipped_by_when(
    step: &JobV2Step,
    ctx: &ExecCtx<'_>,
) -> Result<bool, DispatchError> {
    let Some(expr) = &step.when else {
        return Ok(false);
    };
    let tctx = ctx.template_ctx();
    let matched = evaluate_bool_expr(expr, &tctx)
        .map_err(|err| DispatchError::JobExecution(format!("when expr: {err}")))?;
    if matched {
        return Ok(false);
    }
    emit_job_event_lossy(
        &ctx.audit,
        ctx.task_id(),
        V2AuditEventKind::StepSkipped {
            step_id: step.id.clone(),
            reason: when_false_skip_reason(expr),
        },
    );
    // A skipped auto-task step stays `skipped` to later waits: a
    // successful no-op is not accepted prerequisite evidence.
    if let Some(name) = step.auto_task_name() {
        record_skipped_auto_task_step(step, name, ctx)?;
    }
    Ok(true)
}

/// Run a top-level step whose `when:` admitted it (or that has none). Its error
/// stops the job, so a `pr_open` quota refusal that reaches it holds the run.
pub(super) fn run_admitted_step(
    step: &JobV2Step,
    ctx: &ExecCtx<'_>,
) -> Result<StepOutcome, DispatchError> {
    run_audited_step(step, ctx, true, |error| {
        execute::pr_open_quota_hold(ctx, error)
    })
}

/// Run a step between its `StepStarted` and `StepFinished` events. `settle`
/// types the step's error before it is audited and returned.
fn run_audited_step(
    step: &JobV2Step,
    ctx: &ExecCtx<'_>,
    settles_quota: bool,
    settle: impl FnOnce(DispatchError) -> DispatchError,
) -> Result<StepOutcome, DispatchError> {
    ctx.ensure_run_not_terminal()?;
    let step_event_id = emit_job_event(
        &ctx.audit,
        ctx.task_id(),
        V2AuditEventKind::StepStarted {
            step_id: step.id.clone(),
        },
    )
    .map_err(|e| DispatchError::AuditFailed(format!("{e:?}")))?;
    ctx.audit.push_parent_lossy(step_event_id);

    // An auto-task step binds a task and waits for it; it has no retry or
    // recovery activity, and a pass that cannot settle parks the run.
    let (result, lock_wait_ms) =
        orbit_common::fs::lock_wait::measure(|| match step.auto_task_name() {
            Some(name) => run_auto_task_step(step, name, ctx),
            None => run_step_with_retry(step, ctx, settles_quota),
        });

    ctx.audit.pop_parent_lossy();
    let result = result.map_err(settle);
    let (outcome_str, error_message) = match &result {
        Ok(StepOutcome { success: true, .. }) => ("success", None),
        Ok(StepOutcome { message, .. }) => ("failed", message.clone()),
        Err(DispatchError::ReviewEvidenceHold(_)) => ("held", None),
        Err(
            error @ (DispatchError::ForgeUnavailableHold(_)
            | DispatchError::GitObjectLinkEscape(_)
            | DispatchError::SourceInspectionFetchTimeout(_)
            | DispatchError::DeliveryRefused { .. }
            | DispatchError::ClaimedPrimaryCheckoutMoved { .. }
            | DispatchError::FootprintUnavailable(_)),
        ) => ("held", Some(error.to_string())),
        Err(
            error @ (DispatchError::ChildRunCancelled { .. } | DispatchError::RunTerminal { .. }),
        ) => ("cancelled", Some(error.to_string())),
        Err(error @ DispatchError::AutoTaskParked(_)) => ("parked", Some(error.to_string())),
        Err(err) => ("error", Some(err.to_string())),
    };
    let error_message =
        error_message.map(|message| orbit_common::security::redaction::redact_all(&message));
    // The code the failure handoff is given, kept beside the step's message.
    let error_code = error_message.as_ref().map(|message| match &result {
        Ok(outcome) => handoff_error_code(
            &DispatchError::JobExecution(message.clone()),
            outcome.failure_code.as_ref(),
        )
        .to_string(),
        Err(error) => handoff_error_code(error, error.step_failure_code().as_ref()).to_string(),
    });
    emit_job_event_lossy(
        &ctx.audit,
        ctx.task_id(),
        V2AuditEventKind::StepFinished {
            lock_wait_ms: Some(lock_wait_ms),
            step_id: step.id.clone(),
            outcome: outcome_str.to_string(),
            error_message,
            error_code,
            error_diagnostic: result
                .as_ref()
                .err()
                .and_then(DispatchError::error_diagnostic),
        },
    );

    result
}

pub(super) fn run_step_with_retry(
    step: &JobV2Step,
    ctx: &ExecCtx<'_>,
    settles_quota: bool,
) -> Result<StepOutcome, DispatchError> {
    let Some(retry) = &step.retry else {
        // No retry wrapper — single attempt.
        return match run_step_body(step, ctx) {
            Ok(outcome) if outcome.success => Ok(outcome),
            // [DANI-10438] A declared-failed outcome is the recovery leaf's
            // case, not a bypass of it.
            Ok(outcome) => {
                ctx.ensure_run_not_terminal()?;
                recover_or_return_original(
                    step,
                    ctx,
                    StepFailure::Outcome(outcome),
                    1,
                    1,
                    settles_quota,
                )
            }
            Err(err) if err.is_non_retryable() => {
                emit_denied_if_applicable(&err, &step.id, &ctx.audit, ctx.task_id());
                if err.allows_recovery() {
                    ctx.ensure_run_not_terminal()?;
                    recover_or_return_original(
                        step,
                        ctx,
                        StepFailure::Error(err),
                        1,
                        1,
                        settles_quota,
                    )
                } else {
                    Err(err)
                }
            }
            Err(err) => {
                ctx.ensure_run_not_terminal()?;
                recover_or_return_original(step, ctx, StepFailure::Error(err), 1, 1, settles_quota)
            }
        };
    };

    let mut last_err: Option<DispatchError> = None;
    // [ORB-10449] Keep the last failing attempt's diagnostic. A step that fails
    // via `Ok(success: false)` — every CLI agent-loop failure, including the
    // step-completion protocol violation — used to have its message dropped on
    // retry exhaustion, leaving the run's terminal error as the generic
    // "completed with success=false" fallback.
    let mut last_failed_outcome: Option<StepOutcome> = None;
    let max_attempts = retry.max_attempts.max(1);
    // Full-jitter backoff (ORB-10006): parallel workers retrying the same
    // failing dependency draw sleeps from independent entropy-backed streams
    // instead of waking in lockstep.
    let mut jitter = JitterRng::from_entropy();
    for attempt in 0..max_attempts {
        match run_step_body(step, ctx) {
            Ok(outcome) => {
                if outcome.success {
                    return Ok(outcome);
                }
                // [ORB-14269] Preserve declared blockers and upgrade refusals.
                // A verified model refusal also makes another attempt under
                // this step's frozen crew waste a provider invocation.
                // Test these directly since the recovery table returns the
                // first match and a blocker may quote another class's marker.
                let error_code = outcome
                    .failure_code
                    .as_ref()
                    .map(orbit_types::workflow::StepFailureCode::as_str);
                let message = outcome.message.as_deref();
                if orbit_types::workflow::is_task_blocked_by_agent(error_code, message)
                    || orbit_types::workflow::is_upgrade_pending(error_code, message)
                    || outcome.failure_code.as_ref().is_some_and(
                        orbit_types::workflow::StepFailureCode::is_model_access_refused,
                    )
                {
                    ctx.ensure_run_not_terminal()?;
                    return recover_or_return_original(
                        step,
                        ctx,
                        StepFailure::Outcome(outcome),
                        attempt + 1,
                        max_attempts,
                        settles_quota,
                    );
                }
                // Treat a "not-success-but-no-error" outcome as retryable:
                // another attempt may succeed. This is the block-level outcome
                // contract, and the CLI agent-loop leaf reaches it
                // for every provider-level failure — timeout, nonzero exit, and
                // the [ORB-10449] step-completion protocol violation.
                last_err = None;
                last_failed_outcome = Some(outcome);
            }
            Err(err) if err.is_non_retryable() => {
                emit_denied_if_applicable(&err, &step.id, &ctx.audit, ctx.task_id());
                return if err.allows_recovery() {
                    ctx.ensure_run_not_terminal()?;
                    recover_or_return_original(
                        step,
                        ctx,
                        StepFailure::Error(err),
                        attempt + 1,
                        max_attempts,
                        settles_quota,
                    )
                } else {
                    Err(err)
                };
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
        if attempt + 1 >= max_attempts {
            break;
        }
        ctx.ensure_run_not_terminal()?;
        // `compute_backoff_ms` yields the deterministic cap-growth bound;
        // the actual sleep is a full-jitter draw in [0, bound].
        let backoff_ms = jitter.full_jitter(compute_backoff_ms(retry, attempt));
        emit_job_event_lossy(
            &ctx.audit,
            ctx.task_id(),
            V2AuditEventKind::StepRetry {
                step_id: step.id.clone(),
                attempt: attempt + 1,
                next_backoff_ms: backoff_ms,
            },
        );
        thread::sleep(Duration::from_millis(backoff_ms));
        ctx.ensure_run_not_terminal()?;
    }

    // Retries exhausted. [DANI-10438] Whether the last attempt errored or
    // completed with `success: false`, the step's recovery activity gets one
    // shot before the failure is returned.
    let failure = match last_err {
        Some(err) => StepFailure::Error(err),
        None => StepFailure::Outcome(last_failed_outcome.unwrap_or(StepOutcome {
            success: false,
            output: Value::Null,
            message: None,
            failure_code: None,
        })),
    };
    ctx.ensure_run_not_terminal()?;
    recover_or_return_original(
        step,
        ctx,
        failure,
        max_attempts,
        max_attempts,
        settles_quota,
    )
}

pub(super) fn step_fs_profile(step: &JobV2Step) -> Option<&str> {
    match &step.body {
        JobV2StepBody::Target(target) => target.fs_profile.as_deref(),
        _ => None,
    }
}

pub(super) fn step_activity_name(step: &JobV2Step) -> String {
    match &step.body {
        JobV2StepBody::Target(target) => target
            .activity_name
            .clone()
            .unwrap_or_else(|| target_activity_label(target)),
        JobV2StepBody::TargetRef(target) => target.target.clone(),
        JobV2StepBody::Parallel { .. } => "parallel".to_string(),
        JobV2StepBody::FanOut { .. } => "fan_out".to_string(),
        JobV2StepBody::Loop { .. } => "loop".to_string(),
    }
}

pub(super) fn target_activity_label(target: &TargetStep) -> String {
    match &target.spec {
        ActivityV2Spec::AgentLoop(_) => "agent_loop".to_string(),
        ActivityV2Spec::Deterministic(spec) => spec.action.clone(),
    }
}

pub(super) fn compute_backoff_ms(retry: &RetrySpec, attempt_index: u32) -> u64 {
    match retry.backoff_strategy {
        BackoffStrategy::Exponential => exponential_backoff_u64(
            retry.initial_backoff_ms,
            attempt_index.min(20),
            retry.backoff_cap_ms,
        ),
        BackoffStrategy::Linear => retry
            .initial_backoff_ms
            .saturating_mul(attempt_index as u64 + 1)
            .min(retry.backoff_cap_ms),
    }
}

pub(super) fn emit_denied_if_applicable(
    err: &DispatchError,
    step_id: &str,
    audit: &Arc<V2AuditWriter>,
    task_id: Option<&str>,
) {
    if matches!(err, DispatchError::ToolDenied { .. }) {
        emit_job_event_lossy(
            audit,
            task_id,
            V2AuditEventKind::StepDenied {
                step_id: step_id.to_string(),
                reason: orbit_common::security::redaction::redact_all(&err.to_string()),
            },
        );
    }
}

pub(super) fn run_step_body(
    step: &JobV2Step,
    ctx: &ExecCtx<'_>,
) -> Result<StepOutcome, DispatchError> {
    match &step.body {
        JobV2StepBody::Target(t) => run_target(step, t, ctx),
        // A resolved `script:` ref is retained as a TargetRef: the load
        // validated its manifest, and each attempt checks the grant against
        // a fresh snapshot of the bytes before the host runs them.
        JobV2StepBody::TargetRef(r)
            if r.target
                .starts_with(orbit_types::workflow::activity_job::SCRIPT_REF_PREFIX) =>
        {
            run_script_target(step, r, ctx)
        }
        // A decision act's step loads what it runs from the approved
        // request at each attempt; its target names no catalog entry.
        JobV2StepBody::TargetRef(r)
            if r.target
                .starts_with(orbit_types::workflow::activity_job::DECISION_ACT_REF_PREFIX) =>
        {
            run_script_act_target(step, r, ctx)
        }
        JobV2StepBody::TargetRef(r) => Err(DispatchError::JobValidation(format!(
            "step `{}`: target ref `{}` was not resolved — caller must run \
             `resolve_job_target_refs` at load time before dispatch",
            step.id, r.target
        ))),
        JobV2StepBody::Parallel { parallel } => run_parallel(step, parallel, ctx),
        JobV2StepBody::FanOut { fan_out, fan_in } => run_fan_out(step, fan_out, fan_in, ctx),
        JobV2StepBody::Loop { loop_ } => run_loop(step, loop_, ctx),
    }
}

// ---------------------------------------------------------------------------
// Target
// ---------------------------------------------------------------------------
