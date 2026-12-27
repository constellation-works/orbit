//! Failure-chain and cancellation fields for one run-detail response.
//!
//! These ride on the dashboard's run object only. The shared run projection,
//! the run list, and the CLI keep their existing shapes.

use orbit_types::workflow::PipelineState;
use serde_json::{Value, json};

use super::{Command, Operation};
use crate::app::run::read_run_state;
use crate::app::run::run_failure_cause;
use crate::app::run::run_failure_context;
use crate::app::run::{
    RunFailureCause, RunFailureContextProfile, RunFailureContextWarning, RunFailureEvidence,
};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::{JobRun, JobRunState, V2AuditEventFilter};

/// Exact phrase when a cancelled run has no recorded reason.
const NO_REASON_RECORDED: &str = "no reason recorded";

impl<'a> Command<'a, Option<RunFailureCause>> {
    /// Read the deepest recorded cause, falling back to the run's own evidence.
    pub fn failure_cause(run: &'a JobRun) -> Self {
        Self::new(Operation::command("run", "failure-root"), move |core| {
            Ok(failure_cause(core.run()?, run))
        })
    }
}

/// The deepest recorded cause of `run`, falling back to its own evidence.
fn failure_cause(rt: &Run, run: &JobRun) -> Option<RunFailureCause> {
    let state = read_state(rt.stored(), &run.run_id);
    let chain = failure_root(rt, run, state.as_ref()).filter(|cause| {
        [cause.step.as_deref(), cause.message.as_deref()]
            .into_iter()
            .flatten()
            .any(|text| !text.trim().is_empty())
    });
    chain.or_else(|| {
        run_failure_cause(
            rt.stored(),
            run,
            RunFailureContextProfile::DeepestObserved,
            &mut log_failure_warning,
        )
        .ok()
    })
}

/// The sentence the run page shows as `failure_root` for `run`: what stopped
/// the failed descendant behind it. `None` when no descendant failed or its
/// code is not one Orbit defines. Attention reads it here, so both surfaces
/// walk the same children from the same checkpoint.
pub(crate) fn failure_root_sentence(runtime: &Run, run: &JobRun) -> Option<String> {
    let state = read_state(runtime.stored(), &run.run_id);
    failure_root(runtime, run, state.as_ref())?.sentence
}

/// The diagnostic cause line the dashboard's task detail shows for `run`.
pub(crate) fn failure_root_line(runtime: &Run, run: &JobRun) -> Option<String> {
    let cause = failure_cause(runtime, run)?;
    format_cause_line(
        &cause.run_id,
        &cause.state.to_string(),
        cause.step.as_deref(),
        cause.message.as_deref(),
    )
}

fn format_cause_line(
    run_id: &str,
    state: &str,
    step: Option<&str>,
    message: Option<&str>,
) -> Option<String> {
    let step = step.map(str::trim).filter(|text| !text.is_empty());
    let message = message.map(str::trim).filter(|text| !text.is_empty());
    if step.is_none() && message.is_none() {
        return None;
    }
    let mut line = format!("{run_id} {state}");
    if let Some(step) = step {
        line.push_str(" at ");
        line.push_str(step);
    }
    if let Some(message) = message {
        line.push_str(" - ");
        line.push_str(message);
    }
    Some(line)
}

/// Attach `failure_root` and `cancellation` to the detail run object.
///
/// `failure_root` is the deepest failed, timed-out, cancelled, or interrupted
/// descendant, or null when this run has none. A successful or skipped child
/// is not followed, so a drain of successful leaves is not walked. Ties at the
/// same depth keep the earlier child dispatch. `cancellation` is set only for
/// a cancelled run. Its `reason` is the recorded text, or [`NO_REASON_RECORDED`]
/// when the record has none. A failed supplementary read is logged and left
/// out; it does not fail the detail page.
pub(super) fn attach_run_failure_context(
    runtime: &Run,
    run: &JobRun,
    state: Option<&PipelineState>,
    full: &mut Value,
) {
    full["failure_root"] =
        failure_root(runtime, run, state).map_or(Value::Null, |cause| cause.to_failure_root_json());
    full["cancellation"] = if run.state == JobRunState::Cancelled {
        cancellation_value(runtime.stored(), run, state)
    } else {
        Value::Null
    };
}

/// The deepest failed descendant, through the shared failure query. Every
/// read this profile makes is supplementary, so it is logged, never raised.
fn failure_root(
    runtime: &Run,
    run: &JobRun,
    state: Option<&PipelineState>,
) -> Option<RunFailureCause> {
    run_failure_context(
        runtime,
        run,
        state,
        RunFailureContextProfile::DeepestObserved,
        &mut log_failure_warning,
    )
    .map_err(|error| {
        tracing::warn!(run_id = %run.run_id, %error, "failure root unavailable");
    })
    .ok()?
    .causes
    .into_iter()
    .next()
}

/// The diagnostic each skipped supplementary read has always logged.
fn log_failure_warning(warning: &RunFailureContextWarning) {
    let error = &warning.error;
    match warning.evidence {
        RunFailureEvidence::ChildRun => tracing::warn!(
            child_run_id = %warning.run_id,
            %error,
            "failure root skipped a child run"
        ),
        RunFailureEvidence::Checkpoint => tracing::warn!(
            run_id = %warning.run_id,
            %error,
            "failure root continued without a child's pipeline state"
        ),
        RunFailureEvidence::AuditSteps => tracing::warn!(
            run_id = %warning.run_id,
            %error,
            "failure root omitted audit steps"
        ),
    }
}

fn read_state(runtime: &Stored, run_id: &str) -> Option<PipelineState> {
    read_run_state(runtime, run_id).unwrap_or_else(|error| {
        tracing::warn!(
            run_id,
            %error,
            "failure root continued without a child's pipeline state"
        );
        None
    })
}

fn cancellation_value(runtime: &Stored, run: &JobRun, state: Option<&PipelineState>) -> Value {
    if let Some(cancel) = state.and_then(|state| state.pull_drain.drain_cancel.as_ref()) {
        return json!({
            "actor": owned(Some(cancel.actor.as_str())),
            "source": owned(Some(cancel.source.as_str())),
            "reason": reason_text(cancel.reason.as_deref()),
            "at": cancel.requested_at,
        });
    }
    if let Some(value) = cancellation_from_audit(runtime, run) {
        return value;
    }
    if let Some(policy) = state.and_then(|state| state.task_cancellation_policy.as_ref())
        && let Some(provenance) = &policy.provenance
        && let Some(actor) = owned(Some(&provenance.actor))
    {
        return json!({
            "actor": actor,
            "source": Value::Null,
            "reason": reason_text(provenance.reason.as_deref()),
            "at": run.finished_at,
        });
    }
    json!({
        "actor": Value::Null,
        "source": Value::Null,
        "reason": NO_REASON_RECORDED,
        "at": run.finished_at,
    })
}

fn cancellation_from_audit(runtime: &Stored, run: &JobRun) -> Option<Value> {
    let rows = crate::runtime::list_v2_audit_events(
        runtime,
        V2AuditEventFilter {
            workspace_id: String::new(),
            run_id: Some(run.run_id.clone()),
            event_type: Some("run.cancelled".to_string()),
            source: Some("v2_envelope".to_string()),
            limit: Some(1),
            oldest_first: false,
            ..V2AuditEventFilter::default()
        },
    )
    .map_err(|error| {
        tracing::warn!(
            run_id = %run.run_id,
            %error,
            "run detail omitted the cancellation audit"
        );
    })
    .ok()?;
    let row = rows.into_iter().next()?;
    let payload = serde_json::from_str::<Value>(&row.payload_json).unwrap_or_else(|error| {
        tracing::warn!(
            run_id = %run.run_id,
            %error,
            "run detail could not read the cancellation audit"
        );
        Value::Null
    });
    let actor = json_text(&payload, "actor").or_else(|| owned(Some(row.agent_identity.as_str())));
    Some(json!({
        "actor": actor,
        "source": json_text(&payload, "source"),
        "reason": reason_text(json_text(&payload, "reason").as_deref()),
        "at": row.ts,
    }))
}

fn json_text(value: &Value, key: &str) -> Option<String> {
    owned(value.get(key).and_then(Value::as_str))
}

fn owned(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn reason_text(reason: Option<&str>) -> String {
    owned(reason).unwrap_or_else(|| NO_REASON_RECORDED.to_string())
}
