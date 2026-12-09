//! Deterministic steps of `blocked_task_recovery_pipeline`.
//!
//! `prepare_blocked_task_recovery` re-checks the episode and builds the
//! `final_recovery` agent's input; `apply_blocked_task_recovery` hands the
//! agent's decision to the shared applier and removes the run's checkout. The
//! decisions themselves live in the sibling `blocked_recovery` module; the
//! engine dispatcher (`adapter::engine_host::actions::dispatch`) only routes
//! the two actions here.

use orbit_engine::DispatchError;
use orbit_types::workflow::FAULT_JUDGED_BY_FIELD;
use serde_json::{Map, Value, json};

use super::backstop::{
    apply_blocked_task_recovery, prepare_blocked_task_recovery, remove_recovery_checkout,
};
use crate::OrbitRuntime;
use crate::app::task::{
    BACKSTOP_DECISIONS, BACKSTOP_LANE_CONTRACT, BlockedRecoveryInput, BlockedRecoveryPreparation,
    FinalRecoveryOutcome,
};

/// `prepare_blocked_task_recovery`: `proceed: false` with a `reason` when the
/// episode moved on, otherwise the agent's input under `recovery` and the
/// episode echoed under `episode` for the apply step. The input restricts the
/// agent to the decisions this lane applies and names the failed run's
/// retained candidate.
pub(crate) fn prepare(
    runtime: &OrbitRuntime,
    action: &str,
    input: &Value,
    recovery_run_id: Option<&str>,
) -> Result<Value, DispatchError> {
    let run_id = recovery_run_id.ok_or_else(|| {
        DispatchError::action_failed(action, "a recovery step must run inside a pipeline run")
    })?;
    let episode = BlockedRecoveryInput::from_json(input)
        .map_err(|error| DispatchError::action_failed(action, error))?;
    let preparation = prepare_blocked_task_recovery(runtime, &episode, run_id)
        .map_err(|error| DispatchError::action_failed(action, error.to_string()))?;
    Ok(match preparation {
        BlockedRecoveryPreparation::Skip { reason } => json!({
            "proceed": false,
            "reason": reason,
            "episode": episode.to_json(),
        }),
        BlockedRecoveryPreparation::Ready(prepared) => {
            let checkout = prepared.checkout.to_string_lossy().to_string();
            let candidate_workflow_failure = prepared
                .error_message
                .contains(orbit_types::workflow::PR_CANDIDATE_WORKFLOW_FAILURE_MARKER);
            let mut output = json!({
                "proceed": true,
                "episode": episode.to_json(),
                "recovery": {
                    "task_id": episode.task_id,
                    "run_id": prepared.failed_run_id,
                    "workspace_path": checkout,
                    "repo_root": checkout,
                    "failed_step_id": prepared.failed_step_id,
                    "activity_name": prepared.job_id.unwrap_or_default(),
                    "error_message": prepared.error_message,
                    "base_ref": prepared.base_ref,
                    "base_sha": prepared.base_sha,
                    "decisions": BACKSTOP_DECISIONS.iter().filter(|kind| !(candidate_workflow_failure && **kind == "rerun_ci")).collect::<Vec<_>>(),
                    "lane_contract": BACKSTOP_LANE_CONTRACT,
                    "retained_candidate": prepared.retained_candidate.to_json(),
                },
            });
            if candidate_workflow_failure {
                output["recovery"]["workflow_run_failure"] = json!({"classification":"candidate_owned","evidence":output["recovery"]["error_message"]});
            }
            output
        }
    })
}

/// `apply_blocked_task_recovery`: apply the agent's decision and report what
/// the applier did.
pub(crate) fn apply(
    runtime: &OrbitRuntime,
    action: &str,
    input: &Value,
    recovery_run_id: Option<&str>,
) -> Result<Value, DispatchError> {
    let run_id = recovery_run_id.ok_or_else(|| {
        DispatchError::action_failed(action, "a recovery step must run inside a pipeline run")
    })?;
    let prepared = input
        .get("prepared")
        .ok_or_else(|| DispatchError::action_failed(action, "`prepared` is required"))?;
    let episode = prepared
        .get("episode")
        .ok_or_else(|| DispatchError::action_failed(action, "`prepared.episode` is required"))
        .and_then(|value| {
            BlockedRecoveryInput::from_json(value)
                .map_err(|error| DispatchError::action_failed(action, error))
        })?;
    let base_ref = prepared
        .pointer("/recovery/base_ref")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            DispatchError::action_failed(action, "`prepared.recovery.base_ref` is required")
        })?;
    let decision = input.get("result").and_then(decision_result);
    let outcome =
        apply_blocked_task_recovery(runtime, &episode, run_id, base_ref, decision.as_ref());
    // The checkout is the run's own scratch; remove it whatever the outcome.
    let cleanup = remove_recovery_checkout(runtime.base(), run_id);
    let outcome =
        outcome.map_err(|error| DispatchError::action_failed(action, error.to_string()))?;
    cleanup.map_err(|error| DispatchError::action_failed(action, error.to_string()))?;
    Ok(json!({
        "status": "succeeded",
        "task_id": episode.task_id,
        "decision": decision
            .as_ref()
            .and_then(|value| value.get("decision"))
            .cloned()
            .unwrap_or(Value::Null),
        "outcome": outcome_name(&outcome),
    }))
}

/// The decision object an agent step returned: exactly the keys of its
/// response envelope's `result`, without the invocation metadata Orbit merges
/// into the step output, except the provider it ran on, which replaces any
/// `fault_judged_by` the agent wrote. `None` when the envelope was missing or
/// invalid.
pub(super) fn decision_result(output: &Value) -> Option<Value> {
    if output
        .get("response_envelope_valid")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return None;
    }
    let fields = output.get("response_result_fields")?.as_array()?;
    let mut decision = Map::new();
    for field in fields {
        let field = field.as_str()?;
        decision.insert(field.to_string(), output.get(field)?.clone());
    }
    decision.remove(FAULT_JUDGED_BY_FIELD);
    if let Some(provider) = output.get("provider").filter(|value| value.is_string()) {
        decision.insert(FAULT_JUDGED_BY_FIELD.to_string(), provider.clone());
    }
    Some(Value::Object(decision))
}

fn outcome_name(outcome: &FinalRecoveryOutcome) -> &'static str {
    match outcome {
        FinalRecoveryOutcome::Resume { .. } => "resume",
        FinalRecoveryOutcome::Completed { .. } => "completed",
        FinalRecoveryOutcome::Rejected => "rejected",
        FinalRecoveryOutcome::Archived => "archived",
        FinalRecoveryOutcome::Requeued => "requeued",
        FinalRecoveryOutcome::Escalated { .. } => "escalated",
        FinalRecoveryOutcome::Refused { .. } => "refused",
    }
}
