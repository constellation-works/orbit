use super::*;

pub(in crate::app::run::resume::source_repair) fn refuse(message: impl Into<String>) -> OrbitError {
    OrbitError::JobValidation(format!("source repair refused: {}", message.into()))
}

/// A refusal that waits on an operator decision (discard the candidate or
/// select an explicit source). Reports exactly as the [`refuse`] text it
/// carries; only [`hold_operator_source_repair_refusal`] classifies it.
/// Integrity and authority refusals use [`refuse`] and stay failures, except
/// a pushed head that is not the reviewed publication head, which is an
/// operator decision in `published_head` [ORB-29909].
pub(in crate::app::run::resume::source_repair) fn refuse_operator_decision(
    message: impl Into<String>,
) -> OrbitError {
    OrbitError::SourceRepairOperatorDecisionRefused {
        message: format!("source repair refused: {}", message.into()),
    }
}

/// Hold an operator-decision source-repair refusal without changing its text.
///
/// Only `owner_published_candidate` applies this. Shared helpers keep the
/// refusal reporting as a job-validation error, so requeue, explicit source
/// repair, handoff and completion stay failures.
pub(in crate::app::run::resume::source_repair) fn hold_operator_source_repair_refusal(
    error: OrbitError,
) -> OrbitError {
    match error {
        OrbitError::SourceRepairOperatorDecisionRefused { message } => {
            OrbitError::DeliveryRefused {
                cause: None,
                refusal: workflow::DeliveryRefusal::SourceRepairDecision,
                message,
            }
        }
        other => other,
    }
}

/// A refusal caused by the run's state; reports exactly as the [`refuse`] text
/// it carries, with the reason attached for callers to classify.
pub(in crate::app::run::resume::source_repair) fn refuse_run_state(
    reason: SourceRepairRunStateRefusal,
    message: impl Into<String>,
) -> OrbitError {
    OrbitError::SourceRepairRunStateRefused {
        reason,
        message: format!("source repair refused: {}", message.into()),
    }
}

/// A named authority refusal; reports exactly as the [`refuse`] text it replaced.
pub(in crate::app::run::resume::source_repair) fn refuse_authority(
    code: SourceRepairAuthorityRefusal,
) -> OrbitError {
    OrbitError::SourceRepairAuthorityRefused(code)
}

pub(in crate::app::run::resume::source_repair) fn digest(
    value: &impl serde::Serialize,
) -> Result<String, OrbitError> {
    serde_json::to_vec(value)
        .map(|bytes| sha256_hex(&bytes))
        .map_err(|error| refuse(format!("unreadable evidence: {error}")))
}

/// The persisted evidence digest of a repair source run. Its key order is part
/// of the digest bytes (`serde_json/preserve_order`), so changing it would
/// refuse every repair whose binding was written under the old order.
pub(in crate::app::run::resume::source_repair) fn run_evidence_digest(
    run: &JobRun,
    checkpoints: &PipelineState,
    definition: &JobV2,
) -> Result<String, OrbitError> {
    digest(&json!({"run":run,"steps":run.steps,"checkpoints":checkpoints,"definition":definition}))
}

pub(in crate::app::run::resume::source_repair) fn task_digest(
    task: &Task,
) -> Result<String, OrbitError> {
    digest(&json!({
        "meaning": orbit_automation::review::task_meaning_digest(task)
            .map_err(|e| refuse(e.to_string()))?,
        "required_tools": task.required_tools,
        "crew": task.crew,
        "crew_source": task.crew_source,
        "complexity": task.complexity,
    }))
}

pub(in crate::app::run::resume::source_repair) fn field<'a>(
    value: &'a Value,
    name: &str,
) -> Result<&'a str, OrbitError> {
    value
        .get(name)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| refuse(format!("missing checkpoint field {name}")))
}

/// Corroborate an authenticated publication without selecting authority from
/// reference order. Historical PRs remain intact; contradictory identities do
/// not become valid merely because another reference matches.
pub(in crate::app::run::resume::source_repair) fn task_pr_association(
    task: &Task,
    number: &str,
    url: &str,
) -> Result<(), OrbitError> {
    let mut associated = false;
    for reference in task
        .external_refs
        .iter()
        .filter(|reference| reference.system == orbit_types::task::GITHUB_PR_EXTERNAL_REF_SYSTEM)
    {
        if reference.id == number {
            // Key-only references are a supported persisted format. Repository
            // authority comes from the host checkpoints, origin and provider.
            if reference.url.as_deref().is_some_and(|value| value != url) {
                return Err(refuse_authority(
                    SourceRepairAuthorityRefusal::PrAssociationRepositoryConflict,
                ));
            }
            associated = true;
        } else if reference.url.as_deref() == Some(url) {
            return Err(refuse_authority(
                SourceRepairAuthorityRefusal::PrAssociationNumberConflict,
            ));
        }
    }
    if !associated {
        return Err(refuse_authority(
            SourceRepairAuthorityRefusal::PrAssociationMissing,
        ));
    }
    Ok(())
}
