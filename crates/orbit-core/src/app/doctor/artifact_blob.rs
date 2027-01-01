//! Operator-scoped inspection and repair of missing task artifact payload blobs.

use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all;
use orbit_store::contract::{ArtifactBlobRepairReport, ArtifactBlobRepairRequest};
use orbit_types::task::{TaskWriteProvenance, TaskWriteSurface};
use std::path::PathBuf;

use crate::Core;

/// Inspect (dry-run) or repair (`confirm = true`) missing task artifact blobs.
pub(super) fn artifact_blobs(
    core: &Core,
    task_ids: Vec<String>,
    source_paths: Vec<PathBuf>,
    acknowledge_loss: bool,
    reason: Option<String>,
    confirm: bool,
) -> Result<ArtifactBlobRepairReport, OrbitError> {
    let stored = core.stored()?;
    if confirm {
        stored.ensure_coordination_task_write_permitted()?;
    }
    let base = stored.base();
    let actor = match base.actor().os_user() {
        Some(user) => format!("human:{user}"),
        None => {
            let label = base.actor().label.trim();
            if label.is_empty() {
                "operator".to_string()
            } else {
                label.to_string()
            }
        }
    };
    let redacted_reason = reason.map(|raw| redact_all(&raw));
    let request = ArtifactBlobRepairRequest {
        task_ids,
        source_paths,
        acknowledge_loss,
        reason: redacted_reason,
        actor,
        write_provenance: Some(TaskWriteProvenance::new(Some(TaskWriteSurface::Cli), None)),
        confirm,
    };
    stored
        .stores()
        .task_artifacts()
        .repair_artifact_blobs(&request)
}
