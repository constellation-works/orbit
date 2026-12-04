//! Validate a migration archive before publishing its bundles and index.

use orbit_common::OrbitError;
use orbit_types::task::validate_orb_task_id;
use std::collections::BTreeSet;
use std::path::Path;

use super::archive;
use super::manifest::{TaskMigrationManifest, read_manifest, validate_manifest};
use crate::boundary::import::{StagedBundle, commit_import};
use crate::contract::{ImportConflictPolicy, ImportOutcome};
use crate::driver::file::task_bundle::read_bundle_at;
use crate::repository::task_index::TaskRegistryStore;

/// Import tasks from a tar.zst archive into the local registry.
///
/// `target_workspace_id` overrides the destination; otherwise the archive's
/// source workspace is used (registering it if unknown). Conflicts on
/// already-used ids are resolved by `policy`.
///
/// After that selection, and before any workspace registration, canonical
/// bundle write, or task binding, a relation target under a prefix this
/// registry knows — or under a prefix of an id this import will register —
/// must already be registered or be one of the final ids this import will
/// land. A miss names the source task, the relation type and the missing
/// target and leaves the destination unchanged. A prefix this import does
/// not register, and that the registry has never issued, may still dangle.
/// Cycles and other failures that surface only while the index is rebuilt
/// still roll back fresh bundles and a workspace registration this import
/// created.
///
/// Import is a restore of existing records, not a create-time assessment:
/// a source task with no complexity stays unlabeled (`None`) so re-import
/// stays byte-identical and historical gaps are not rewritten. New work
/// from auto-task mint uses [`orbit_types::task::TaskComplexity::Unassessed`].
pub fn import_tasks(
    registry: &TaskRegistryStore,
    archive_path: &Path,
    target_workspace_id: Option<&str>,
    policy: ImportConflictPolicy,
) -> Result<ImportOutcome, OrbitError> {
    // ---- Phase 1: validate everything before touching any state. ----
    let staging = tempfile::Builder::new()
        .prefix("orbit-task-import-")
        .tempdir()
        .map_err(|e| OrbitError::Io(e.to_string()))?;
    archive::extract_archive(archive_path, staging.path())?;

    let manifest = read_manifest(staging.path())?;
    validate_manifest(&manifest)?;

    let staged = stage_bundles(staging.path(), &manifest)?;
    commit_import(
        registry,
        archive_path,
        target_workspace_id,
        policy,
        &manifest,
        staged,
    )
}

/// Read + validate every bundle referenced by the manifest into memory. Any
/// integrity failure aborts before state is touched.
fn stage_bundles(
    staging: &Path,
    manifest: &TaskMigrationManifest,
) -> Result<Vec<StagedBundle>, OrbitError> {
    let mut staged = Vec::with_capacity(manifest.task_ids.len());
    let mut seen = BTreeSet::new();
    for id in &manifest.task_ids {
        validate_orb_task_id(id)?;
        if !seen.insert(id.clone()) {
            return Err(OrbitError::InvalidInput(format!(
                "archive manifest lists task '{id}' more than once"
            )));
        }
        let dir = staging.join(archive::BUNDLES_DIR).join(id);
        if !dir.is_dir() {
            return Err(OrbitError::Store(format!(
                "archive manifest references '{id}' but its bundle is missing"
            )));
        }
        // read_bundle_at validates the envelope, jsonl rows, and artifact hashes.
        let bundle = read_bundle_at(&dir)?;
        if bundle.envelope.id != *id {
            return Err(OrbitError::Store(format!(
                "archive bundle '{id}' contains mismatched envelope id '{}'",
                bundle.envelope.id
            )));
        }
        staged.push(StagedBundle {
            source_id: id.clone(),
            bundle,
            staging_dir: dir,
        });
    }
    Ok(staged)
}
