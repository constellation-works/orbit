//! Short approval effects whose truth depends on current owner records.

use orbit_common::governance::floor::act_config_floor_reason;
use orbit_common::governance::task::task_id_alias_str;
use orbit_common::security::redaction::{is_sensitive_env_name, redact_all};
use orbit_config::config_key_options;
use orbit_store::contract::ExecutionClaimPhase;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::JobRunState;
use serde_json::Value;

use crate::app::task::{self, TaskPublicationPort, TaskRunReadPort};
use crate::runtime::Run;

pub(super) struct ObservedPreview {
    pub(super) effect: String,
    pub(super) repair_pull_request: Option<u64>,
}

impl From<String> for ObservedPreview {
    fn from(effect: String) -> Self {
        Self {
            effect,
            repair_pull_request: None,
        }
    }
}

pub(super) fn observed(
    rt: &Run,
    jobs: &(impl TaskPublicationPort + TaskRunReadPort),
    operation: &str,
    call: &Value,
) -> Option<ObservedPreview> {
    match operation {
        "orbit.task.recover_claim" => recover_claim(rt, call).map(Into::into),
        "orbit.task.resume_delivery" => resume_delivery(rt, jobs, call),
        _ => None,
    }
}

fn recover_claim(rt: &Run, call: &Value) -> Option<String> {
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
    Some(format!(
        "Ends the {phase} claim {} for {} and moves the task to {}.",
        claim.claim_id,
        target.id,
        status.cli_name(),
    ))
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
