use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::workflow::automation::ConditionAudit;

use super::enable::{ConditionEnablePreview, ConditionStallCleared, enable_preview};
use super::evaluate::{ConditionDefinition, condition_consumer, condition_refusal};
use super::status::condition_definition_for;
use crate::app::automation::AutomationAutoTaskPort;
use crate::app::port::AutomationAutoTask;
use crate::runtime::Host;
use crate::runtime::Run;

/// The enable dry run of a condition auto-task (§9): what enabling it now
/// would baseline or fire, and whether `max_matches` refuses it. Writes
/// nothing.
pub(crate) fn auto_task_enable_preview(
    rt: &Run,
    name: &str,
) -> Result<ConditionEnablePreview, OrbitError> {
    let auto_tasks = AutomationAutoTask(rt.host());
    let definition = auto_tasks
        .validated_auto_task_definition(name)?
        .ok_or_else(|| auto_tasks.auto_task_missing_error(name, true))?;
    let condition = ConditionDefinition::of_auto_task(&definition).ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "auto-task '{name}' has no condition; --dry-run previews condition definitions \
             only"
        ))
    })?;
    enable_preview(rt, &condition, Utc::now())
}

/// Clear a condition's stall (§8, §9): the operator's acknowledgement
/// that a storm, loop or oscillation was looked at. Audited, fenced, and
/// refused off the owner. The next pass evaluates normally; a cause that
/// persists stalls it again.
pub(crate) fn clear_condition_stall(
    rt: &Host,
    selector: &str,
    reason: &str,
) -> Result<ConditionStallCleared, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    if let Some(refusal) = condition_refusal(rt.stored()) {
        return Err(OrbitError::InvalidInput(format!(
            "clear-stall runs on the workspace owner; this checkout is {refusal}"
        )));
    }
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(OrbitError::InvalidInput(
            "clear-stall needs a reason for the audit record".into(),
        ));
    }
    let found = condition_definition_for(rt, selector)?;
    let consumer = condition_consumer(rt.stored(), found.carrier, &found.name)?;
    let store = rt.stored().sqlite_store()?;
    let state = store
        .read()
        .and_then(|snapshot| snapshot.condition().state(&consumer))?
        .ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "{} '{}' has no condition state yet; nothing is stalled",
                found.carrier.kind(),
                found.name
            ))
        })?;
    let Some(stall) = state.stall.clone() else {
        return Err(OrbitError::InvalidInput(format!(
            "{} '{}' is not stalled",
            found.carrier.kind(),
            found.name
        )));
    };
    let audit = ConditionAudit {
        consumer: consumer.clone(),
        action: "clear_stall".into(),
        actor: rt.base().actor().resolve_write_label(None, None)?,
        at: Utc::now(),
        reason: reason.to_string(),
        stall: Some(stall.clone()),
    };
    let mut next = state.clone();
    next.stall = None;
    next.generation += 1;
    if !store
        .write(|tx| orbit_automation::condition::commit_audited_state(tx, &state, &next, &audit))?
    {
        return Err(OrbitError::InvalidInput(
            "the condition moved while clearing; refresh and retry".into(),
        ));
    }
    Ok(ConditionStallCleared {
        consumer,
        cleared: stall,
        audit,
    })
}
