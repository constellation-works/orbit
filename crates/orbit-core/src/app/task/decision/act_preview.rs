//! Short approval effects whose truth depends on current owner records.

use orbit_common::governance::floor::act_config_floor_reason;
use orbit_common::governance::task::task_id_alias_str;
use orbit_common::security::redaction::{is_sensitive_env_name, redact_all};
use orbit_config::config_key_options;
use orbit_store::contract::ExecutionClaimPhase;
use orbit_types::task::{Task, TaskStatus};
use orbit_types::workflow::JobRunState;
use serde_json::Value;

use crate::app::task::{self, TaskPublicationPort, TaskRunReadPort};
use crate::runtime::Run;

pub(super) struct ObservedPreview {
    pub(super) effect: String,
    pub(super) target: Task,
    pub(super) complete: bool,
    pub(super) repair_pull_request: Option<u64>,
}

pub(super) fn observed(
    rt: &Run,
    jobs: &(impl TaskPublicationPort + TaskRunReadPort),
    operation: &str,
    call: &Value,
) -> Option<ObservedPreview> {
    match operation {
        "orbit.task.recover_claim" => recover_claim(rt, call),
        "orbit.task.resume_delivery" => resume_delivery(rt, jobs, call),
        _ => None,
    }
}

/// Which normalized inputs the current effect and its card fully describe.
/// Keep new or free-form fields visible in the exact account by default.
pub(super) fn complete(operation: &str, call: &Value) -> bool {
    let covered: &[&str] = match operation {
        "orbit.task.update" => &["id", "task_id", "status"],
        "orbit.task.reject" | "orbit.task.repilot" => &["id", "task_id"],
        "orbit.task.requeue" => &["id", "task_id", "discard_candidate"],
        "orbit.task.recover_claim" => &["claim_id", "expected_phase", "status"],
        // The repair card visibly calls out its instructions.
        "orbit.task.resume_delivery" => &["id", "task_id", "run_id", "diagnosis"],
        "orbit.workflow.run.resume" => &["id"],
        "orbit.pipeline.cancel" => &["run_id", "confirm"],
        "orbit.config.set" => &["key", "old_value", "value"],
        _ => return false,
    };
    call.as_object().is_some_and(|fields| {
        !fields.is_empty() && fields.keys().all(|key| covered.contains(&key.as_str()))
    })
}

fn recover_claim(rt: &Run, call: &Value) -> Option<ObservedPreview> {
    let status: TaskStatus = call["status"].as_str()?.parse().ok()?;
    if status == TaskStatus::Done {
        return None;
    }
    let id = call["claim_id"].as_str()?;
    let claim = task::inspect_execution_claims(rt.stored())
        .ok()?
        .into_iter()
        .find(|inspection| inspection.claim.claim_id == id)?
        .claim;
    if matches!(
        claim.phase,
        ExecutionClaimPhase::Revoked | ExecutionClaimPhase::Landed
    ) {
        return None;
    }
    let phase = task::execution_claim_phase_label(claim.phase);
    if call["expected_phase"].as_str()? != phase {
        return None;
    }
    let target = task::observe_task(rt.stored(), &claim.task_id).ok()?;
    Some(ObservedPreview {
        effect: format!(
            "Ends the {phase} claim {} for {} and moves the task to {}.",
            claim.claim_id,
            target.id,
            status.cli_name(),
        ),
        target,
        complete: complete("orbit.task.recover_claim", call),
        repair_pull_request: None,
    })
}

fn resume_delivery(
    rt: &Run,
    jobs: &(impl TaskPublicationPort + TaskRunReadPort),
    call: &Value,
) -> Option<ObservedPreview> {
    let target = task::observe_task(rt.stored(), task_id_alias_str(call)?).ok()?;
    let source = call["run_id"].as_str()?;
    if target.job_run_id.as_deref()? != source {
        return None;
    }
    let run = jobs.stored_job_run(source).ok()??;
    if run.run_id != source || !run.state.is_terminal() || run.state == JobRunState::Success {
        return None;
    }
    let publication = jobs.stopped_publication_identity(&target).ok()??;
    let number = publication.number.parse::<u64>().ok()?;
    if number == 0
        || publication.branch.trim().is_empty()
        || publication.base_branch.trim().is_empty()
    {
        return None;
    }
    Some(ObservedPreview {
        effect: format!(
            "If pull request #{number} is still open, an agent repairs {}, pushes to it, and \
             sends the task back to review.",
            target.id
        ),
        target,
        // The pull request in the summary stands for the run only when
        // the authenticated publication names that run as its publisher.
        complete: publication.publisher == source && complete("orbit.task.resume_delivery", call),
        repair_pull_request: Some(number),
    })
}

pub(super) fn displayable_setting(key: &str) -> bool {
    act_config_floor_reason(key).is_none()
        && key.len() <= 128
        && key.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                && !is_sensitive_env_name(part)
                && !matches!(
                    part.to_ascii_lowercase().as_str(),
                    "env" | "environment" | "env_vars" | "environment_variables"
                )
                && !part.to_ascii_lowercase().contains("webhook")
        })
}

pub(super) fn setting_preview(
    key: &str,
    current: Option<&str>,
    call: &Value,
) -> (Option<String>, Option<String>) {
    let old = current.and_then(|value| displayable_value(key, value));
    let target = match (current, &old) {
        (None, _) => Some(format!("{key} is unset")),
        (_, Some(value)) => Some(format!("{key} = {value}")),
        (Some(_), None) => None,
    };
    let effect = (|| {
        let expected: Value = serde_json::from_str(call["old_value"].as_str()?).ok()?;
        let from = match old {
            Some(value) if value == expected => value.to_string(),
            None if current.is_none() && expected.is_null() => "unset".into(),
            _ => return None,
        };
        let to = displayable_value(key, call["value"].as_str()?)?;
        Some(format!("Changes {key} from {from} to {to}."))
    })();
    (effect, target)
}

fn displayable_value(key: &str, raw: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(raw).ok()?;
    let declared_choice = value.as_str().is_some_and(|choice| {
        config_key_options(key).contains(&choice) && redact_all(choice) == choice
    });
    let canonical = value.to_string();
    ((value.is_boolean() || value.is_number() || declared_choice)
        && redact_all(raw) == raw
        && redact_all(&canonical) == canonical)
        .then_some(value)
}
