//! Terminal failure hook dispatch, preserving the original step error.

use super::*;

/// Invoke the job's terminal failure hook once, preserving the original step
/// error regardless of the hook outcome. ADR-0246 keeps this separate from
/// retry recovery: the hook may publish a recoverable candidate, but it never
/// claims that the failed step succeeded.
pub(in crate::activity_job::job_executor) fn attempt_failure_activity(
    step: &JobV2Step,
    ctx: &ExecCtx<'_>,
    original_err: &DispatchError,
    failure_code: Option<&orbit_types::workflow::StepFailureCode>,
) {
    let Some(failure) = &ctx.failure_activity else {
        return;
    };
    if let Err(error) = ctx.ensure_run_not_terminal() {
        tracing::warn!(
            target: "orbit.engine.job_executor",
            run_id = %ctx.run_id,
            failed_step_id = %step.id,
            failure_activity = %failure.name,
            error = %error,
            "skipping terminal failure activity because the run is already terminal"
        );
        return;
    }
    let pipeline = ctx.pipeline_value();
    let error_code = handoff_error_code(original_err, failure_code);
    // The rendered message stays the diagnostic. A recoverable conflict also
    // carries its paths as a typed array so a path containing ", " is not
    // split out of that text on the way back.
    let mut input = serde_json::json!({
        "failed_step_id": step.id,
        "activity_name": step_activity_name(step),
        "error_code": error_code,
        "error_message": original_err.to_string(),
        "job_input": ctx.input,
        "pipeline": pipeline,
        "run_id": ctx.run_id,
    });
    if let DispatchError::RecoverableVcsConflict(conflict) = original_err {
        input["conflicting_paths"] = serde_json::json!(conflict.conflicting_paths);
    }
    let dispatch = dispatch_v2_activity_without_run_id_injection(V2DispatchInput {
        activity_name: &failure.name,
        spec: &failure.spec,
        fs_profile: step_fs_profile(step),
        input: input.clone(),
        audit: ctx.audit.clone(),
        run_id: &ctx.run_id,
        host: Some(ctx.host),
    });
    match dispatch {
        Ok(dispatch) => {
            persist_dispatch_invocation(ctx, &failure.name, &input, &dispatch);
            if dispatch.success
                && let Err(error) = ctx.host.checkpoint_failure_activity(
                    &ctx.run_id,
                    &failure.name,
                    &step.id,
                    &dispatch.output,
                )
            {
                tracing::warn!(
                    target: "orbit.engine.job_executor",
                    run_id = %ctx.run_id,
                    failed_step_id = %step.id,
                    failure_activity = %failure.name,
                    error = %error,
                    "terminal failure activity evidence could not be checkpointed; preserving original step error"
                );
            }
            if !dispatch.success {
                tracing::warn!(
                    target: "orbit.engine.job_executor",
                    run_id = %ctx.run_id,
                    failed_step_id = %step.id,
                    failure_activity = %failure.name,
                    "terminal failure activity completed without success"
                );
            }
        }
        Err(error) => tracing::warn!(
            target: "orbit.engine.job_executor",
            run_id = %ctx.run_id,
            failed_step_id = %step.id,
            failure_activity = %failure.name,
            error = %error,
            "terminal failure activity failed; preserving original step error"
        ),
    }
}

/// The code of a failed step: the class of its error, else the typed code the
/// step declared.
pub(in crate::activity_job::job_executor) fn handoff_error_code<'a>(
    error: &DispatchError,
    typed: Option<&'a orbit_types::workflow::StepFailureCode>,
) -> &'a str {
    match error.failure_code() {
        "pipeline_step_failed" => typed
            .map(orbit_types::workflow::StepFailureCode::as_str)
            .unwrap_or("pipeline_step_failed"),
        classified => classified,
    }
}
