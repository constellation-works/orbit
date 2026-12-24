//! One attempt of a `target: script:<name>` step (script steps §4–§5).
//!
//! The host checks the grant, snapshots the script and runs it under the
//! script profile ([`crate::Dispatch::run_script_step`]). This side decides
//! what the answer means for the step and records it: valid stdout JSON is
//! the step's output; invalid output fails without retry; a nonzero exit,
//! a signal, a timeout or a scratch breach is `Ok(success = false)` with
//! `{exit_code, signal}` as output, which the retry loop retries per the
//! step's `retry`; a refusal is a non-retryable error. Every attempt,
//! refusals included, leaves one `script.execution` audit event.

use orbit_common::process::Launch;
use orbit_types::workflow::activity_job::{
    DECISION_ACT_REQUEST_KEY, DECISION_ACT_SCRIPT_TARGET, SCRIPT_REF_PREFIX, ScriptExecutionRecord,
    TargetRef, script_failure,
};

use super::*;
use crate::activity_job::script_stdout_output;
use crate::activity_job::step_child::StepProcessRecord;
use crate::context::{
    ScriptActEnd, ScriptActLoaded, ScriptStepEnd, ScriptStepOutputs, ScriptStepRan,
    ScriptStepRequest, ScriptStepRun,
};

/// Lines of the log tail a failed attempt's message carries.
const FAILURE_LOG_TAIL_LINES: usize = 20;

/// Bytes of that tail, at most.
const FAILURE_LOG_TAIL_BYTES: usize = 4 * 1024;

/// What a `free_form` line's attempt is called where a script's name would
/// stand: its act kind.
const LINE_LABEL: &str = "free_form";

pub(super) fn run_script_target(
    step: &JobV2Step,
    target: &TargetRef,
    ctx: &ExecCtx<'_, impl Dispatch + ?Sized>,
) -> Result<StepOutcome, DispatchError> {
    let script = target
        .target
        .strip_prefix(SCRIPT_REF_PREFIX)
        .unwrap_or(&target.target)
        .to_string();
    let input = {
        let tctx = ctx.template_ctx();
        render_input(target.default_input.as_ref(), &ctx.input, &tctx, None)?
    };
    let request = ScriptStepRequest {
        run_id: ctx.run_id.clone(),
        step_id: step.id.clone(),
        script: script.clone(),
        input,
        workspace_path: ctx
            .input
            .get("workspace_path")
            .and_then(Value::as_str)
            .filter(|path| !path.trim().is_empty())
            .map(str::to_string),
        timeout_seconds: (target.timeout_seconds > 0).then_some(target.timeout_seconds),
    };
    run_script_request(step, script, &request, ctx)
}

/// One attempt of a `decision-act:script` step (operator acts §4.3): the
/// host loads the approved act the run was started for from the decision
/// request the run input names, and the script step's executor runs it: a
/// saved script unchanged, an unsaved line with the `host` capability of
/// its approval. The run input supplies only the request id; the script
/// and its input, or the line, come from the approved record. How the
/// attempt ended is recorded on the act's row whatever it was.
pub(super) fn run_script_act_target(
    step: &JobV2Step,
    target: &TargetRef,
    ctx: &ExecCtx<'_, impl Dispatch + ?Sized>,
) -> Result<StepOutcome, DispatchError> {
    if target.target != DECISION_ACT_SCRIPT_TARGET {
        return Err(DispatchError::JobValidation(format!(
            "step `{}`: `{}` is not a decision act target; the one target is `{DECISION_ACT_SCRIPT_TARGET}`",
            step.id, target.target
        )));
    }
    let request_id = ctx
        .input
        .get(DECISION_ACT_REQUEST_KEY)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            DispatchError::JobValidation(format!(
                "step `{}`: a decision act run names its request as `{DECISION_ACT_REQUEST_KEY}`",
                step.id
            ))
        })?
        .to_string();
    let loaded = match ctx.host.load_script_act(&ctx.run_id, &request_id) {
        Ok(loaded) => loaded,
        Err(refusal) => {
            let script = refusal.script.unwrap_or_default();
            emit_script_execution(
                ctx,
                &step.id,
                ScriptExecutionRecord {
                    script: script.clone(),
                    outcome: "refused".to_string(),
                    refusal_code: Some(refusal.code.to_string()),
                    message: Some(refusal.message.clone()),
                    platform: Some(std::env::consts::OS.to_string()),
                    ..ScriptExecutionRecord::default()
                },
            );
            ctx.host.record_script_act(
                &ctx.run_id,
                &request_id,
                &ScriptActEnd::Failed {
                    code: refusal.code.to_string(),
                    message: refusal.message.clone(),
                    output: None,
                },
            );
            return Err(DispatchError::ScriptRefused {
                code: refusal.code,
                step_id: step.id.clone(),
                script,
                message: refusal.message,
            });
        }
    };
    let (result, is_line) = match loaded {
        ScriptActLoaded::Script { script, input } => {
            let request = ScriptStepRequest {
                run_id: ctx.run_id.clone(),
                step_id: step.id.clone(),
                script: script.clone(),
                input,
                // The act runs in the workspace root, read-only, as a script
                // step of a job with no worktree does.
                workspace_path: None,
                timeout_seconds: (target.timeout_seconds > 0).then_some(target.timeout_seconds),
            };
            (run_script_request(step, script, &request, ctx), false)
        }
        ScriptActLoaded::Line(line) => {
            let process = step_process(&step.id, ctx)?;
            let attempt = ctx.host.run_script_line(
                &ctx.run_id,
                &step.id,
                &line,
                Launch::recorded(&|pid| process.record(pid)),
            );
            let settled = close_step_process(&step.id, process).and_then(|()| {
                settle_script_attempt(step, LINE_LABEL, "the approved line", attempt, ctx)
            });
            (settled, true)
        }
    };
    ctx.host
        .record_script_act(&ctx.run_id, &request_id, &script_act_end(&result, is_line));
    result
}

/// What an act's row records of one attempt.
fn script_act_end(result: &Result<StepOutcome, DispatchError>, is_line: bool) -> ScriptActEnd {
    match result {
        // A line has no output of its own: its row says how it exited.
        Ok(outcome) if outcome.success && is_line => ScriptActEnd::Applied {
            output: serde_json::json!({ "exit_code": 0, "signal": null, "timed_out": false }),
        },
        Ok(outcome) if outcome.success => ScriptActEnd::Applied {
            output: outcome.output.clone(),
        },
        Ok(outcome) => {
            let code = if outcome.output["timed_out"] == true {
                script_failure::TIMEOUT
            } else if outcome.output["signal"].is_number() {
                script_failure::SIGNALED
            } else if outcome.output["exit_code"].is_number() {
                script_failure::EXITED
            } else {
                script_failure::SCRATCH_CAP_EXCEEDED
            };
            ScriptActEnd::Failed {
                code: code.to_string(),
                message: outcome.message.clone().unwrap_or_default(),
                output: Some(outcome.output.clone()),
            }
        }
        Err(error) => ScriptActEnd::Failed {
            code: error.failure_code().to_string(),
            message: error.to_string(),
            output: None,
        },
    }
}

/// Run one built attempt through the host and settle it as a script step.
fn run_script_request(
    step: &JobV2Step,
    script: String,
    request: &ScriptStepRequest,
    ctx: &ExecCtx<'_, impl Dispatch + ?Sized>,
) -> Result<StepOutcome, DispatchError> {
    let process = step_process(&step.id, ctx)?;
    let attempt = ctx
        .host
        .run_script_step(request, Launch::recorded(&|pid| process.record(pid)));
    close_step_process(&step.id, process)?;
    settle_script_attempt(step, &script, &format!("script `{script}`"), attempt, ctx)
}

fn step_process<'a>(
    step_id: &str,
    ctx: &'a ExecCtx<'_, impl ?Sized>,
) -> Result<StepProcessRecord<'a>, DispatchError> {
    StepProcessRecord::new(&ctx.audit)
        .map_err(|error| DispatchError::JobExecution(format!("step `{step_id}`: {error}")))
}

/// A failed record is an error of the store. It must not pass for the refusal
/// that the host reports for a script it could not start.
fn close_step_process(step_id: &str, process: StepProcessRecord<'_>) -> Result<(), DispatchError> {
    process
        .close()
        .map_err(|error| DispatchError::JobExecution(format!("step `{step_id}`: {error}")))
}

/// Settle the host's answer for one attempt. `script` names the attempt in
/// a step error and `subject` in a failure message: a script by its name,
/// an approved line as what it is.
fn settle_script_attempt(
    step: &JobV2Step,
    script: &str,
    subject: &str,
    attempt: ScriptStepRun,
    ctx: &ExecCtx<'_, impl ?Sized>,
) -> Result<StepOutcome, DispatchError> {
    match attempt {
        ScriptStepRun::Refused {
            code,
            message,
            mut record,
        } => {
            record.outcome = "refused".to_string();
            record.refusal_code = Some(code.to_string());
            record.message = Some(message.clone());
            emit_script_execution(ctx, &step.id, *record);
            Err(DispatchError::ScriptRefused {
                code,
                step_id: step.id.clone(),
                script: script.to_string(),
                message,
            })
        }
        ScriptStepRun::Ran(ran) => settle_script_run(step, script, subject, *ran, ctx),
    }
}

fn settle_script_run(
    step: &JobV2Step,
    script: &str,
    subject: &str,
    ran: ScriptStepRan,
    ctx: &ExecCtx<'_, impl ?Sized>,
) -> Result<StepOutcome, DispatchError> {
    let ScriptStepRan {
        end,
        stdout,
        stdout_over_cap,
        output_schema,
        log,
        mut record,
        outputs,
    } = ran;
    record.log_blob_ref = ctx.audit.write_blob(&log);
    record.stdout_bytes = Some(stdout.len() as u64);
    let (exit_code, signal) = match end {
        ScriptStepEnd::Exited(code) => (Some(code), None),
        ScriptStepEnd::Signaled(signal) => (None, Some(signal)),
        ScriptStepEnd::TimedOut | ScriptStepEnd::ScratchCapExceeded => (None, None),
    };
    record.exit_code = exit_code;
    record.signal = signal;
    record.timed_out = end == ScriptStepEnd::TimedOut;
    record.outcome = match end {
        ScriptStepEnd::Exited(_) => "exited",
        ScriptStepEnd::Signaled(_) => "signaled",
        ScriptStepEnd::TimedOut => "timed_out",
        ScriptStepEnd::ScratchCapExceeded => "scratch_cap_exceeded",
    }
    .to_string();

    if end == ScriptStepEnd::Exited(0) {
        return match script_stdout_output(&stdout, stdout_over_cap, &output_schema) {
            Ok(output) => match outputs {
                ScriptStepOutputs::Rejected { code, message } => {
                    let message = format!("{subject} exited 0 but {message}");
                    record.failure_code = Some(code.to_string());
                    record.message = Some(message.clone());
                    emit_script_execution(ctx, &step.id, record);
                    Err(DispatchError::ScriptOutputFiles {
                        code,
                        step_id: step.id.clone(),
                        message,
                    })
                }
                ScriptStepOutputs::Kept(set) => {
                    record.output_set_id = Some(set.set_id.clone());
                    record.output_files = set.files.clone();
                    emit_script_execution(ctx, &step.id, record);
                    record_pipeline_with_files(ctx, &step.id, output.clone(), &set);
                    Ok(StepOutcome {
                        success: true,
                        output,
                        message: None,
                        failure_code: None,
                    })
                }
                ScriptStepOutputs::None => {
                    emit_script_execution(ctx, &step.id, record);
                    record_pipeline(ctx, &step.id, output.clone());
                    Ok(StepOutcome {
                        success: true,
                        output,
                        message: None,
                        failure_code: None,
                    })
                }
            },
            Err(reason) => {
                record.failure_code = Some(script_failure::OUTPUT_INVALID.to_string());
                record.message = Some(reason.clone());
                emit_script_execution(ctx, &step.id, record);
                Err(DispatchError::ScriptOutputInvalid {
                    step_id: step.id.clone(),
                    script: script.to_string(),
                    message: reason,
                })
            }
        };
    }

    let (failure_code, what) = match end {
        ScriptStepEnd::Exited(code) => (None, format!("exited {code}")),
        ScriptStepEnd::Signaled(signal) => (None, format!("was killed by signal {signal}")),
        ScriptStepEnd::TimedOut => (
            Some(script_failure::TIMEOUT),
            "outlived its timeout and was killed".to_string(),
        ),
        ScriptStepEnd::ScratchCapExceeded => (
            Some(script_failure::SCRATCH_CAP_EXCEEDED),
            "outgrew its scratch cap and was killed".to_string(),
        ),
    };
    let prefix = failure_code
        .map(|code| format!("{code}: "))
        .unwrap_or_default();
    let tail = log_tail(&log);
    let message = if tail.is_empty() {
        format!("{prefix}{subject} {what}")
    } else {
        format!("{prefix}{subject} {what}; log tail:\n{tail}")
    };
    record.failure_code = failure_code.map(str::to_string);
    record.message = Some(message.clone());
    emit_script_execution(ctx, &step.id, record);
    let output = serde_json::json!({
        "exit_code": exit_code,
        "signal": signal,
        "timed_out": end == ScriptStepEnd::TimedOut,
    });
    record_pipeline(ctx, &step.id, output.clone());
    Ok(StepOutcome {
        success: false,
        output,
        message: Some(message),
        failure_code: None,
    })
}

/// The last lines of a failed attempt's log, bounded.
fn log_tail(log: &[u8]) -> String {
    let text = String::from_utf8_lossy(log);
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let start = lines.len().saturating_sub(FAILURE_LOG_TAIL_LINES);
    let tail = lines[start..].join("\n");
    if tail.len() <= FAILURE_LOG_TAIL_BYTES {
        return tail;
    }
    let mut cut = tail.len() - FAILURE_LOG_TAIL_BYTES;
    while !tail.is_char_boundary(cut) {
        cut += 1;
    }
    tail[cut..].to_string()
}

fn emit_script_execution(
    ctx: &ExecCtx<'_, impl ?Sized>,
    step_id: &str,
    record: ScriptExecutionRecord,
) {
    emit_job_event_lossy(
        &ctx.audit,
        ctx.task_id(),
        V2AuditEventKind::ScriptExecution {
            step_id: step_id.to_string(),
            record: Box::new(record),
        },
    );
}
