use serde::Serialize;
use std::borrow::Cow;

use super::definition::PR_READER_STATUS_ONLY_MESSAGE;
use super::{OrbitError, REQUEUE_REASON_REQUIRED_MESSAGE};
use crate::error::*;
use crate::governance::authorization::AuthorizationDenial;

pub(super) fn default_not_found_guidance(kind: NotFoundKind, id: &str) -> Cow<'static, str> {
    match kind {
        NotFoundKind::Task => Cow::Borrowed("; see `orbit task list` for valid task IDs"),
        NotFoundKind::Friction => {
            Cow::Borrowed("; see `orbit friction list` for valid friction IDs")
        }
        NotFoundKind::JobRun => {
            if orbit_types::task::is_valid_orb_task_id(id) {
                Cow::Owned(format!(
                    "; see `orbit run history` for valid run IDs, or use `orbit task show {id} \
                     --fields delivery` for a task's delivery run"
                ))
            } else {
                Cow::Borrowed("; see `orbit run history` for valid run IDs")
            }
        }
        NotFoundKind::Job => Cow::Borrowed("; see `orbit job list` for valid job IDs"),
        NotFoundKind::Tool => {
            Cow::Borrowed("; see `orbit tool list` or MCP `tools/list` for valid tool names")
        }
        NotFoundKind::Workspace => {
            Cow::Borrowed("; see `orbit workspace list` for registered workspaces")
        }
        _ => Cow::Borrowed(""),
    }
}

pub(super) fn not_found_message(kind: NotFoundKind, id: &str, guidance: Option<&str>) -> String {
    // This synthetic partition represents an initialized data root without a
    // registered workspace. It is an internal routing key, so show the setup
    // action instead of presenting that key as a workspace the operator can
    // find.
    if kind == NotFoundKind::Workspace && id == "ws_unbound-data-dir" {
        return concat!(
            "workspace not found; run `orbit workspace init` from a project ",
            "or pass `--workspace <workspace>`"
        )
        .to_string();
    }

    // Explicit guidance (for example a spelling suggestion or an artifact's
    // owning task) is more specific than the default listing.
    let guidance = guidance
        .map(Cow::Borrowed)
        .unwrap_or_else(|| default_not_found_guidance(kind, id));
    format!("{kind} not found: {id}{guidance}")
}

pub(super) fn task_delivery_unavailable_message(task_id: &str, remedy: &str) -> String {
    format!(
        "no task delivery run in this workspace was submitted with task '{task_id}'; delivery evidence exists only for tasks submitted by a delivery run in this workspace — use `{remedy}` instead"
    )
}

pub(super) fn serialize_authorization_denial<S: serde::Serializer>(
    denial: &AuthorizationDenial,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(denial)
}

pub(super) fn serialize_task_delivery_unavailable<S: serde::Serializer>(
    task_id: &str,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    OrbitError::InvalidInput(task_delivery_unavailable_message(
        task_id,
        &format!("orbit task show {task_id}"),
    ))
    .serialize(serializer)
}

pub(super) fn serialize_unknown_workspace_selector<S: serde::Serializer>(
    unknown: &UnknownWorkspaceSelector,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    OrbitError::InvalidInput(unknown.message()).serialize(serializer)
}

/// The [`OrbitError::InvalidInput`] message an
/// [`OrbitError::InspectionCrewUnavailable`] reason reads as.
pub(super) fn inspection_crew_unavailable_message(reason: &str) -> String {
    format!(
        "{}: {reason}",
        orbit_types::workflow::INSPECTION_CREW_UNAVAILABLE_ERROR_CODE
    )
}

pub(super) fn serialize_inspection_crew_unavailable<S: serde::Serializer>(
    reason: &str,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    OrbitError::InvalidInput(inspection_crew_unavailable_message(reason)).serialize(serializer)
}

pub(super) fn serialize_resident_checkpoint_refused<S: serde::Serializer>(
    refusal: &ResidentCheckpointRefused,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    OrbitError::InvalidInput(refusal.message.clone()).serialize(serializer)
}

pub(super) fn serialize_requeue_reason_required<S: serde::Serializer>(
    serializer: S,
) -> Result<S::Ok, S::Error> {
    OrbitError::InvalidInput(REQUEUE_REASON_REQUIRED_MESSAGE.to_string()).serialize(serializer)
}

pub(super) fn serialize_pr_reader_status_only<S: serde::Serializer>(
    serializer: S,
) -> Result<S::Ok, S::Error> {
    OrbitError::Execution(PR_READER_STATUS_ONLY_MESSAGE.to_string()).serialize(serializer)
}

pub(super) fn serialize_footprint_unavailable<S: serde::Serializer>(
    message: &str,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(message)
}

pub(super) fn serialize_absorbed_candidate<S: serde::Serializer>(
    candidate: &CandidateAbsorbed,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&candidate.to_string())
}

pub(super) fn serialize_upgrade_admission_refusal<S: serde::Serializer>(
    refusal: &UpgradeAdmissionRefusal,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&refusal.message)
}

pub(super) fn serialize_workflow_evidence_unavailable<S: serde::Serializer>(
    evidence: &WorkflowEvidenceUnavailable,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&evidence.to_string())
}

pub(super) fn serialize_private_vcs_failure<S: serde::Serializer>(
    failure: &PrivateVcsFailure,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&failure.message)
}

pub(super) fn serialize_forge_push_hold<S: serde::Serializer>(
    failure: &ForgePushHoldFailure,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&failure.message)
}

pub(super) fn serialize_as_store<S: serde::Serializer>(
    message: &str,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    OrbitError::Store(message.to_string()).serialize(serializer)
}

pub(super) fn serialize_as_storage_layer<S: serde::Serializer>(
    layer: &StorageLayer,
    message: &str,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    OrbitError::storage(*layer, false, message).serialize(serializer)
}

/// The untyped error a source-repair authority refusal reports as.
pub(super) fn source_repair_refusal_legacy_error(code: SourceRepairAuthorityRefusal) -> OrbitError {
    if code.reports_as_execution() {
        OrbitError::Execution(code.message())
    } else {
        OrbitError::JobValidation(code.message())
    }
}

pub(super) fn serialize_source_repair_run_state_refusal<S: serde::Serializer>(
    _reason: &SourceRepairRunStateRefusal,
    message: &str,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    OrbitError::JobValidation(message.to_string()).serialize(serializer)
}

pub(super) fn serialize_source_repair_operator_decision<S: serde::Serializer>(
    message: &str,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    OrbitError::JobValidation(message.to_string()).serialize(serializer)
}

pub(super) fn serialize_source_repair_refusal<S: serde::Serializer>(
    code: &SourceRepairAuthorityRefusal,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    source_repair_refusal_legacy_error(*code).serialize(serializer)
}
