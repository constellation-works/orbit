//! Operator-scoped inspection and repair of missing task artifact payload blobs.
//!
//! Dry-run previews open bundles read-only without creating lock files or
//! modifying state (STD-01 §R31). Confirmed repairs acquire each task's native
//! exclusive bundle lock, validate physical ancestor and leaf containment on
//! both source reads and bundle writes (STD-05 §R6/R7), verify exact SHA-256
//! and byte size on single-read `O_NOFOLLOW` source bytes (STD-05 §R21), and
//! publish manifest and history updates through `PendingWriteGuard`.

use chrono::Utc;
use orbit_common::fs::io::apply_no_follow_flags;
use orbit_common::security::release::sha256_hex;
use orbit_common::{ArtifactPayloadFault, NotFoundKind, OrbitError};
use orbit_types::task::{
    ArtifactManifestFileV2, ArtifactManifestV2, ArtifactPayloadLoss, TASK_ARTIFACT_SCHEMA_VERSION,
    TASK_ARTIFACTS_DIR_NAME, TaskEventRowV2,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use super::{TaskV2Store, stamp_pending_events};
use crate::contract::{
    ArtifactBlobCondition, ArtifactBlobRepairAction, ArtifactBlobRepairEntry,
    ArtifactBlobRepairReport, ArtifactBlobRepairRequest,
};
use crate::driver::file::task_bundle::artifact_blob::{
    BlobReadError, reject_symlink_artifact_blob_components, resolve_contained_artifact_blob,
    write_contained_restored_artifact_blob,
};
use crate::driver::file::task_bundle::{
    ManifestBlobReadFailure, read_artifact_manifest_at, read_verified_manifest_blob,
};
use crate::repository::task_bundle::{StatusWrite, next_event_id};

/// One verified local source file whose bytes were read once via `O_NOFOLLOW`
/// and hashed in memory.
struct VerifiedSourceBlob {
    display_path: String,
    bytes: Vec<u8>,
}

/// Validated operator-supplied `--source` input after physical ancestor and
/// symbolic-link checks.
enum ValidatedSource {
    File {
        display_path: String,
        canonical_path: PathBuf,
    },
    Directory {
        files: Vec<(String, PathBuf, u64)>,
    },
}

struct PlannedTaskEntry {
    file: ArtifactManifestFileV2,
    condition: ArtifactBlobCondition,
    detail: Option<String>,
}

struct SourceScanResult {
    matched: BTreeMap<(u64, String), VerifiedSourceBlob>,
    mismatches: Vec<String>,
}

impl TaskV2Store {
    /// Inspect or repair missing artifact payload blobs across registered task
    /// bundles in this workspace.
    ///
    /// When `request.confirm` is `false`, this operation is strictly read-only:
    /// it creates no lock files, modifies no manifests, and writes no blobs.
    /// When `request.confirm` is `true`, it runs inside the partition commit
    /// boundary and acquires each affected task's exclusive bundle write lock.
    pub(crate) fn repair_artifact_blobs(
        &self,
        request: &ArtifactBlobRepairRequest,
    ) -> Result<ArtifactBlobRepairReport, OrbitError> {
        let reason = validate_repair_request(request)?;
        let validated_sources = validate_source_paths(&request.source_paths)?;
        let targets = self.resolve_repair_targets(&request.task_ids)?;

        let mut scanned_entries = 0usize;
        let mut findings_by_task: BTreeMap<String, Vec<PlannedTaskEntry>> = BTreeMap::new();
        for (task_id, bundle_dir) in &targets {
            let Some(manifest) = read_artifact_manifest_for_inspection(bundle_dir)? else {
                continue;
            };
            let mut files = manifest.files;
            files.sort_by(|left, right| left.path.cmp(&right.path));
            let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
            for file in files {
                scanned_entries += 1;
                if let Some((condition, detail)) = inspect_blob_condition(&artifacts_root, &file)? {
                    findings_by_task
                        .entry(task_id.clone())
                        .or_default()
                        .push(PlannedTaskEntry {
                            file,
                            condition,
                            detail,
                        });
                }
            }
        }

        let needed_keys: BTreeSet<(u64, String)> = findings_by_task
            .values()
            .flatten()
            .filter(|entry| {
                matches!(
                    entry.condition,
                    ArtifactBlobCondition::Missing | ArtifactBlobCondition::AcknowledgedLoss
                )
            })
            .map(|entry| (entry.file.size_bytes, entry.file.sha256.clone()))
            .collect();

        let expected_blob_names: BTreeMap<String, BTreeSet<(u64, String)>> = {
            let mut map: BTreeMap<String, BTreeSet<(u64, String)>> = BTreeMap::new();
            for entry in findings_by_task.values().flatten() {
                if matches!(
                    entry.condition,
                    ArtifactBlobCondition::Missing | ArtifactBlobCondition::AcknowledgedLoss
                ) && let Some(name) = Path::new(&entry.file.blob)
                    .file_name()
                    .and_then(|value| value.to_str())
                {
                    map.entry(name.to_string())
                        .or_default()
                        .insert((entry.file.size_bytes, entry.file.sha256.clone()));
                }
            }
            map
        };

        let source_scan = scan_verified_sources(
            &validated_sources,
            &needed_keys,
            &expected_blob_names,
            !needed_keys.is_empty(),
        )?;

        if request.confirm {
            if !source_scan.mismatches.is_empty() {
                return Err(OrbitError::InvalidInput(format!(
                    "verified source mismatch: {}",
                    source_scan.mismatches.join("; ")
                )));
            }
            let refused: Vec<String> = findings_by_task
                .iter()
                .flat_map(|(task_id, entries)| {
                    entries
                        .iter()
                        .filter(|entry| is_corrupt_or_containment(entry.condition))
                        .map(move |entry| {
                            format!(
                                "{task_id}:{} ({})",
                                entry.file.path,
                                entry.detail.as_deref().unwrap_or(entry.condition.as_str())
                            )
                        })
                })
                .collect();
            if !refused.is_empty() {
                return Err(OrbitError::InvalidInput(format!(
                    "refusing to repair damaged or uncontained artifact blob(s): {}",
                    refused.join("; ")
                )));
            }
        }

        if !request.confirm {
            return Ok(build_dry_run_report(
                targets.len(),
                scanned_entries,
                &findings_by_task,
                &source_scan.matched,
                request.acknowledge_loss,
            ));
        }

        let mut report_entries = Vec::new();
        let mut restored_entries = 0usize;
        let mut newly_acknowledged_entries = 0usize;
        let mut missing_entries = 0usize;
        let mut acknowledged_loss_entries = 0usize;
        let mut verified_local_matches = 0usize;
        let mut affected_tasks = BTreeSet::new();

        for (task_id, planned) in &findings_by_task {
            let needs_write = planned.iter().any(|entry| {
                let key = (entry.file.size_bytes, entry.file.sha256.clone());
                let has_match = source_scan.matched.contains_key(&key);
                has_match
                    || (request.acknowledge_loss
                        && entry.condition == ArtifactBlobCondition::Missing)
            });

            if !needs_write {
                for entry in planned {
                    affected_tasks.insert(task_id.clone());
                    let action = match entry.condition {
                        ArtifactBlobCondition::Missing => {
                            missing_entries += 1;
                            ArtifactBlobRepairAction::Unrecoverable
                        }
                        ArtifactBlobCondition::AcknowledgedLoss => {
                            acknowledged_loss_entries += 1;
                            ArtifactBlobRepairAction::AlreadyAcknowledged
                        }
                        _ => ArtifactBlobRepairAction::Refused,
                    };
                    report_entries.push(ArtifactBlobRepairEntry {
                        task_id: task_id.clone(),
                        artifact_path: entry.file.path.clone(),
                        blob: entry.file.blob.clone(),
                        expected_sha256: entry.file.sha256.clone(),
                        expected_size_bytes: entry.file.size_bytes,
                        condition: entry.condition,
                        local_match: false,
                        matched_source: None,
                        action,
                        payload_loss: entry.file.payload_loss.clone(),
                        detail: entry.detail.clone(),
                    });
                }
                continue;
            }

            let task_results = self.apply_task_blob_repairs(
                task_id,
                planned,
                &source_scan.matched,
                request,
                reason.as_deref(),
            )?;
            for item in task_results {
                affected_tasks.insert(task_id.clone());
                if item.local_match {
                    verified_local_matches += 1;
                }
                match item.condition {
                    ArtifactBlobCondition::Missing => missing_entries += 1,
                    ArtifactBlobCondition::AcknowledgedLoss => acknowledged_loss_entries += 1,
                    _ => {}
                }
                match item.action {
                    ArtifactBlobRepairAction::Restored => restored_entries += 1,
                    ArtifactBlobRepairAction::AcknowledgedLoss => newly_acknowledged_entries += 1,
                    _ => {}
                }
                report_entries.push(item);
            }
        }

        Ok(ArtifactBlobRepairReport {
            dry_run: false,
            scanned_tasks: targets.len(),
            scanned_entries,
            affected_tasks: affected_tasks.len(),
            missing_entries,
            acknowledged_loss_entries,
            verified_local_matches,
            restored_entries,
            newly_acknowledged_entries,
            corrupted_or_refused_entries: 0,
            entries: report_entries,
        })
    }

    fn resolve_repair_targets(
        &self,
        task_ids: &[String],
    ) -> Result<Vec<(String, PathBuf)>, OrbitError> {
        let bindings = self.registry.tasks_for_workspace(&self.workspace_id)?;
        let by_id: BTreeMap<String, PathBuf> = bindings
            .into_iter()
            .map(|binding| (binding.task_id, binding.canonical_path))
            .collect();
        if task_ids.is_empty() {
            return Ok(by_id.into_iter().collect());
        }
        let unique: BTreeSet<&str> = task_ids.iter().map(String::as_str).collect();
        let mut selected = Vec::with_capacity(unique.len());
        for task_id in unique {
            let Some(path) = by_id.get(task_id) else {
                return Err(OrbitError::not_found(
                    NotFoundKind::Task,
                    task_id.to_string(),
                ));
            };
            selected.push((task_id.to_string(), path.clone()));
        }
        Ok(selected)
    }

    fn apply_task_blob_repairs(
        &self,
        task_id: &str,
        planned: &[PlannedTaskEntry],
        matched_sources: &BTreeMap<(u64, String), VerifiedSourceBlob>,
        request: &ArtifactBlobRepairRequest,
        reason: Option<&str>,
    ) -> Result<Vec<ArtifactBlobRepairEntry>, OrbitError> {
        self.in_boundary(|| {
            self.with_task_lock(task_id, || {
                let mut bundle = self.bundle_store.read_bundle_lightweight(task_id)?;
                let bundle_dir = self.bundle_store.bundle_path(task_id)?;
                let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
                let mut manifest = bundle.artifact_manifest.take().ok_or_else(|| {
                    OrbitError::Store(format!(
                        "task '{task_id}' artifact manifest disappeared before repair"
                    ))
                })?;

                let planned_paths: BTreeSet<&str> = planned
                    .iter()
                    .map(|entry| entry.file.path.as_str())
                    .collect();
                let now = Utc::now();
                let mut restored_paths = Vec::new();
                let mut acknowledged_paths = Vec::new();
                let mut entries_out = Vec::new();
                let mut manifest_changed = false;

                // Begin the manifest write guard before writing restored blobs
                // or publishing the updated manifest so an interrupted repair
                // settles cleanly through PendingWriteGuard.
                let mut manifest_write = self.bundle_store.begin_manifest_write(task_id)?;

                for file in &mut manifest.files {
                    if !planned_paths.contains(file.path.as_str()) {
                        continue;
                    }
                    // Re-verify live condition under the exclusive bundle lock.
                    let Some((live_condition, live_detail)) =
                        inspect_blob_condition(&artifacts_root, file)?
                    else {
                        continue;
                    };
                    if is_corrupt_or_containment(live_condition) {
                        return Err(OrbitError::InvalidInput(format!(
                            "refusing to repair damaged or uncontained artifact blob '{task_id}:{}': {}",
                            file.path,
                            live_detail.as_deref().unwrap_or(live_condition.as_str())
                        )));
                    }

                    let key = (file.size_bytes, file.sha256.clone());
                    if let Some(source_blob) = matched_sources.get(&key) {
                        if source_blob.bytes.len() as u64 != file.size_bytes
                            || sha256_hex(&source_blob.bytes) != file.sha256
                        {
                            return Err(OrbitError::InvalidInput(format!(
                                "verified source bytes no longer match expected SHA-256 and size for '{task_id}:{}'",
                                file.path
                            )));
                        }
                        write_contained_restored_artifact_blob(
                            &artifacts_root,
                            &file.blob,
                            &source_blob.bytes,
                        )?;
                        read_verified_manifest_blob(&artifacts_root, file).map_err(|failure| {
                            match failure {
                                ManifestBlobReadFailure::Payload(fault) => OrbitError::Store(
                                    format!(
                                        "restored blob verification failed for '{task_id}:{}': {fault:?}",
                                        file.path
                                    ),
                                ),
                                ManifestBlobReadFailure::Error(error) => error.into(),
                            }
                        })?;
                        if file.payload_loss.take().is_some() {
                            manifest_changed = true;
                        }
                        restored_paths.push(file.path.clone());
                        entries_out.push(ArtifactBlobRepairEntry {
                            task_id: task_id.to_string(),
                            artifact_path: file.path.clone(),
                            blob: file.blob.clone(),
                            expected_sha256: file.sha256.clone(),
                            expected_size_bytes: file.size_bytes,
                            condition: live_condition,
                            local_match: true,
                            matched_source: Some(source_blob.display_path.clone()),
                            action: ArtifactBlobRepairAction::Restored,
                            payload_loss: None,
                            detail: None,
                        });
                    } else if request.acknowledge_loss
                        && live_condition == ArtifactBlobCondition::Missing
                    {
                        reject_symlink_artifact_blob_components(&artifacts_root, &file.blob)?;
                        if resolve_contained_artifact_blob(&artifacts_root, &file.blob)?.is_some() {
                            return Err(OrbitError::Store(format!(
                                "artifact blob '{task_id}:{}' reappeared before loss acknowledgment",
                                file.path
                            )));
                        }
                        let loss = ArtifactPayloadLoss {
                            acknowledged_at: now,
                            acknowledged_by: request.actor.clone(),
                            reason: reason
                                .ok_or_else(|| {
                                    OrbitError::InvalidInput(
                                        "--acknowledge-loss requires a non-empty --reason".into(),
                                    )
                                })?
                                .to_string(),
                        };
                        file.payload_loss = Some(loss.clone());
                        manifest_changed = true;
                        acknowledged_paths.push(file.path.clone());
                        entries_out.push(ArtifactBlobRepairEntry {
                            task_id: task_id.to_string(),
                            artifact_path: file.path.clone(),
                            blob: file.blob.clone(),
                            expected_sha256: file.sha256.clone(),
                            expected_size_bytes: file.size_bytes,
                            condition: live_condition,
                            local_match: false,
                            matched_source: None,
                            action: ArtifactBlobRepairAction::AcknowledgedLoss,
                            payload_loss: Some(loss),
                            detail: None,
                        });
                    } else {
                        let action = match live_condition {
                            ArtifactBlobCondition::AcknowledgedLoss => {
                                ArtifactBlobRepairAction::AlreadyAcknowledged
                            }
                            _ => ArtifactBlobRepairAction::Unrecoverable,
                        };
                        entries_out.push(ArtifactBlobRepairEntry {
                            task_id: task_id.to_string(),
                            artifact_path: file.path.clone(),
                            blob: file.blob.clone(),
                            expected_sha256: file.sha256.clone(),
                            expected_size_bytes: file.size_bytes,
                            condition: live_condition,
                            local_match: false,
                            matched_source: None,
                            action,
                            payload_loss: file.payload_loss.clone(),
                            detail: live_detail,
                        });
                    }
                }

                if manifest_changed {
                    manifest_write.publish_manifest(&manifest)?;
                }
                manifest_write.finish()?;
                drop(manifest_write);

                if !restored_paths.is_empty() || !acknowledged_paths.is_empty() {
                    let mut clauses = Vec::new();
                    if !restored_paths.is_empty() {
                        clauses.push(format!(
                            "restored {} blob(s): {}",
                            restored_paths.len(),
                            restored_paths.join(", ")
                        ));
                    }
                    if !acknowledged_paths.is_empty() {
                        clauses.push(format!(
                            "acknowledged {} unrecoverable lost blob(s) (reason: {}): {}",
                            acknowledged_paths.len(),
                            reason.unwrap_or_default(),
                            acknowledged_paths.join(", ")
                        ));
                    }
                    let mut pending = self
                        .bundle_store
                        .begin_pending_write(task_id, StatusWrite::Kept)?;
                    let mut pending_events = vec![TaskEventRowV2 {
                        actor: None,
                        schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                        event_id: next_event_id(&bundle.events),
                        at: now,
                        by: request.actor.clone(),
                        event_type: "artifact_blobs_repaired".to_string(),
                        note: Some(clauses.join("; ")),
                        from_status: None,
                        to_status: None,
                        operation_id: None,
                        decision: None,
                        surface: None,
                        caller: None,
                    }];
                    stamp_pending_events(
                        &mut bundle.events,
                        &mut pending_events,
                        request.write_provenance.as_ref(),
                    );
                    self.bundle_store.append_events(task_id, &pending_events)?;
                    bundle.envelope.updated_at = now;
                    self.bundle_store.publish_pending_envelope(
                        &mut pending,
                        task_id,
                        &bundle.envelope,
                    )?;
                    pending.finish()?;
                    drop(pending);
                    self.publish_task_index(&bundle.envelope, "artifact blob repair")?;
                }

                entries_out.sort_by(|left, right| left.artifact_path.cmp(&right.artifact_path));
                Ok(entries_out)
            })
        })
    }
}

fn validate_repair_request(
    request: &ArtifactBlobRepairRequest,
) -> Result<Option<String>, OrbitError> {
    if request.actor.trim().is_empty() {
        return Err(OrbitError::InvalidInput(
            "repair actor must not be empty".to_string(),
        ));
    }
    for task_id in &request.task_ids {
        orbit_types::task::validate_orb_task_id(task_id)?;
    }
    let trimmed_reason = request
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    if request.acknowledge_loss && trimmed_reason.is_none() {
        return Err(OrbitError::InvalidInput(
            "--acknowledge-loss requires a non-empty --reason".to_string(),
        ));
    }
    if !request.acknowledge_loss && trimmed_reason.is_some() {
        return Err(OrbitError::InvalidInput(
            "--reason is only valid together with --acknowledge-loss".to_string(),
        ));
    }
    if request.confirm && request.source_paths.is_empty() && !request.acknowledge_loss {
        return Err(OrbitError::InvalidInput(
            "--confirm requires at least one repair action: pass --source <PATH> to restore \
             verified blobs, --acknowledge-loss --reason <TEXT> to mark unrecoverable missing \
             blobs as lost, or both"
                .to_string(),
        ));
    }
    Ok(trimmed_reason)
}

fn read_artifact_manifest_for_inspection(
    bundle_dir: &Path,
) -> Result<Option<ArtifactManifestV2>, OrbitError> {
    match fs::symlink_metadata(bundle_dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(OrbitError::InvalidInput(format!(
                "task bundle directory '{}' must not be a symbolic link",
                bundle_dir.display()
            )));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(OrbitError::Io(err.to_string())),
    }
    match read_artifact_manifest_at(bundle_dir) {
        Ok(manifest) => Ok(manifest),
        Err(OrbitError::NotFound {
            kind: NotFoundKind::Task,
            ..
        }) => Ok(None),
        Err(error) => Err(error),
    }
}

fn inspect_blob_condition(
    artifacts_root: &Path,
    file: &ArtifactManifestFileV2,
) -> Result<Option<(ArtifactBlobCondition, Option<String>)>, OrbitError> {
    if let Err(error) = reject_symlink_artifact_blob_components(artifacts_root, &file.blob) {
        return match error {
            BlobReadError::OutsideRoot(blob) => Ok(Some((
                ArtifactBlobCondition::ContainmentViolation,
                Some(format!(
                    "artifact blob '{blob}' resolves outside or through a symbolic link in the task artifact directory"
                )),
            ))),
            other => Err(other.into()),
        };
    }
    match read_verified_manifest_blob(artifacts_root, file) {
        Ok(_) => Ok(None),
        Err(ManifestBlobReadFailure::Payload(ArtifactPayloadFault::Missing)) => {
            if file.payload_loss.is_some() {
                Ok(Some((ArtifactBlobCondition::AcknowledgedLoss, None)))
            } else {
                Ok(Some((ArtifactBlobCondition::Missing, None)))
            }
        }
        Err(ManifestBlobReadFailure::Payload(ArtifactPayloadFault::SizeMismatch)) => Ok(Some((
            ArtifactBlobCondition::SizeMismatch,
            Some(format!(
                "stored blob '{}' size does not match expected {} bytes",
                file.blob, file.size_bytes
            )),
        ))),
        Err(ManifestBlobReadFailure::Payload(ArtifactPayloadFault::DigestMismatch)) => Ok(Some((
            ArtifactBlobCondition::DigestMismatch,
            Some(format!(
                "stored blob '{}' SHA-256 does not match expected {}",
                file.blob, file.sha256
            )),
        ))),
        Err(ManifestBlobReadFailure::Error(BlobReadError::OutsideRoot(blob))) => Ok(Some((
            ArtifactBlobCondition::ContainmentViolation,
            Some(format!(
                "artifact blob '{blob}' resolves outside or through a symbolic link in the task artifact directory"
            )),
        ))),
        Err(ManifestBlobReadFailure::Error(other)) => Err(other.into()),
    }
}

fn is_corrupt_or_containment(condition: ArtifactBlobCondition) -> bool {
    matches!(
        condition,
        ArtifactBlobCondition::SizeMismatch
            | ArtifactBlobCondition::DigestMismatch
            | ArtifactBlobCondition::ContainmentViolation
    )
}

fn build_dry_run_report(
    scanned_tasks: usize,
    scanned_entries: usize,
    findings_by_task: &BTreeMap<String, Vec<PlannedTaskEntry>>,
    matched_sources: &BTreeMap<(u64, String), VerifiedSourceBlob>,
    acknowledge_loss: bool,
) -> ArtifactBlobRepairReport {
    let mut entries = Vec::new();
    let mut missing_entries = 0usize;
    let mut acknowledged_loss_entries = 0usize;
    let mut verified_local_matches = 0usize;
    let mut corrupted_or_refused_entries = 0usize;
    let mut affected_tasks = BTreeSet::new();

    for (task_id, planned) in findings_by_task {
        for entry in planned {
            affected_tasks.insert(task_id.clone());
            let key = (entry.file.size_bytes, entry.file.sha256.clone());
            let matched = if matches!(
                entry.condition,
                ArtifactBlobCondition::Missing | ArtifactBlobCondition::AcknowledgedLoss
            ) {
                matched_sources.get(&key)
            } else {
                None
            };
            let local_match = matched.is_some();
            if local_match {
                verified_local_matches += 1;
            }
            let action = match entry.condition {
                ArtifactBlobCondition::Missing => {
                    missing_entries += 1;
                    if local_match {
                        ArtifactBlobRepairAction::WouldRestore
                    } else if acknowledge_loss {
                        ArtifactBlobRepairAction::WouldAcknowledgeLoss
                    } else {
                        ArtifactBlobRepairAction::Unrecoverable
                    }
                }
                ArtifactBlobCondition::AcknowledgedLoss => {
                    acknowledged_loss_entries += 1;
                    if local_match {
                        ArtifactBlobRepairAction::WouldRestore
                    } else {
                        ArtifactBlobRepairAction::AlreadyAcknowledged
                    }
                }
                ArtifactBlobCondition::SizeMismatch
                | ArtifactBlobCondition::DigestMismatch
                | ArtifactBlobCondition::ContainmentViolation => {
                    corrupted_or_refused_entries += 1;
                    ArtifactBlobRepairAction::Refused
                }
            };
            entries.push(ArtifactBlobRepairEntry {
                task_id: task_id.clone(),
                artifact_path: entry.file.path.clone(),
                blob: entry.file.blob.clone(),
                expected_sha256: entry.file.sha256.clone(),
                expected_size_bytes: entry.file.size_bytes,
                condition: entry.condition,
                local_match,
                matched_source: matched.map(|source| source.display_path.clone()),
                action,
                payload_loss: entry.file.payload_loss.clone(),
                detail: entry.detail.clone(),
            });
        }
    }

    ArtifactBlobRepairReport {
        dry_run: true,
        scanned_tasks,
        scanned_entries,
        affected_tasks: affected_tasks.len(),
        missing_entries,
        acknowledged_loss_entries,
        verified_local_matches,
        restored_entries: 0,
        newly_acknowledged_entries: 0,
        corrupted_or_refused_entries,
        entries,
    }
}

/// Validate every operator-supplied `--source` path up front: reject any
/// symbolic link in any ancestor directory or at the leaf, verify existence,
/// and for directories collect regular files while refusing any symbolic link
/// inside the directory tree.
fn validate_source_paths(paths: &[PathBuf]) -> Result<Vec<ValidatedSource>, OrbitError> {
    let mut validated = Vec::with_capacity(paths.len());
    for raw in paths {
        let canonical = reject_symlink_ancestors_for_source(raw)?;
        let meta = fs::symlink_metadata(&canonical).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                OrbitError::InvalidInput(format!("source path '{}' does not exist", raw.display()))
            } else {
                OrbitError::Io(format!("inspect source path '{}': {err}", raw.display()))
            }
        })?;
        if meta.file_type().is_symlink() {
            return Err(OrbitError::InvalidInput(format!(
                "source path '{}' must not be a symbolic link",
                raw.display()
            )));
        }
        if meta.is_file() {
            validated.push(ValidatedSource::File {
                display_path: raw.display().to_string(),
                canonical_path: canonical,
            });
        } else if meta.is_dir() {
            let mut files = Vec::new();
            collect_contained_source_dir_files(&canonical, &canonical, &mut files)?;
            files.sort_by(|left, right| left.1.cmp(&right.1));
            validated.push(ValidatedSource::Directory { files });
        } else {
            return Err(OrbitError::InvalidInput(format!(
                "source path '{}' must be a regular file or directory",
                raw.display()
            )));
        }
    }
    Ok(validated)
}

/// Walk every component of `raw` from the filesystem root downward, rejecting
/// any symbolic link in any ancestor directory or at the leaf itself (except
/// macOS's well-known top-level OS links `/var`, `/tmp`, and `/etc` pointing
/// to `/private/{var,tmp,etc}`).
fn reject_symlink_ancestors_for_source(raw: &Path) -> Result<PathBuf, OrbitError> {
    if raw.as_os_str().is_empty() {
        return Err(OrbitError::InvalidInput(
            "source path must not be empty".to_string(),
        ));
    }
    let full = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|err| OrbitError::Io(format!("resolve current directory: {err}")))?
            .join(raw)
    };
    let mut current = PathBuf::new();
    for component in full.components() {
        match component {
            Component::Prefix(prefix) => {
                current.push(prefix.as_os_str());
            }
            Component::RootDir => {
                current.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !current.pop() {
                    return Err(OrbitError::InvalidInput(format!(
                        "source path '{}' escapes filesystem root",
                        raw.display()
                    )));
                }
            }
            Component::Normal(segment) => {
                current.push(segment);
                let meta = fs::symlink_metadata(&current).map_err(|err| {
                    if err.kind() == std::io::ErrorKind::NotFound {
                        OrbitError::InvalidInput(format!(
                            "source path '{}' does not exist",
                            raw.display()
                        ))
                    } else {
                        OrbitError::Io(format!(
                            "inspect source path '{}': {err}",
                            current.display()
                        ))
                    }
                })?;
                if meta.file_type().is_symlink() {
                    if is_macos_system_root_symlink(&current) {
                        current = fs::canonicalize(&current).map_err(|err| {
                            OrbitError::Io(format!(
                                "canonicalize system root '{}': {err}",
                                current.display()
                            ))
                        })?;
                    } else {
                        return Err(OrbitError::InvalidInput(format!(
                            "source path '{}' traverses symbolic link '{}'",
                            raw.display(),
                            current.display()
                        )));
                    }
                }
            }
        }
    }
    fs::canonicalize(&current).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            OrbitError::InvalidInput(format!("source path '{}' does not exist", raw.display()))
        } else {
            OrbitError::Io(format!(
                "canonicalize source path '{}': {err}",
                raw.display()
            ))
        }
    })
}

fn is_macos_system_root_symlink(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        let Some(raw) = path.to_str() else {
            return false;
        };
        matches!(raw, "/var" | "/tmp" | "/etc")
            && fs::canonicalize(path)
                .ok()
                .and_then(|canon| canon.to_str().map(ToOwned::to_owned))
                .is_some_and(|canon| {
                    matches!(
                        (raw, canon.as_str()),
                        ("/var", "/private/var")
                            | ("/tmp", "/private/tmp")
                            | ("/etc", "/private/etc")
                    )
                })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

fn collect_contained_source_dir_files(
    canonical_root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf, u64)>,
) -> Result<(), OrbitError> {
    let entries = fs::read_dir(dir).map_err(|err| {
        OrbitError::Io(format!("read source directory '{}': {err}", dir.display()))
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| {
            OrbitError::Io(format!(
                "read entry in source directory '{}': {err}",
                dir.display()
            ))
        })?;
        let child = entry.path();
        let meta = fs::symlink_metadata(&child).map_err(|err| {
            OrbitError::Io(format!("inspect source entry '{}': {err}", child.display()))
        })?;
        if meta.file_type().is_symlink() {
            return Err(OrbitError::InvalidInput(format!(
                "source directory '{}' contains symbolic link '{}'",
                canonical_root.display(),
                child.display()
            )));
        }
        let canonical_child = fs::canonicalize(&child).map_err(|err| {
            OrbitError::Io(format!(
                "canonicalize source entry '{}': {err}",
                child.display()
            ))
        })?;
        if !canonical_child.starts_with(canonical_root) {
            return Err(OrbitError::InvalidInput(format!(
                "source entry '{}' escapes source directory '{}'",
                child.display(),
                canonical_root.display()
            )));
        }
        if meta.is_dir() {
            collect_contained_source_dir_files(canonical_root, &canonical_child, out)?;
        } else if meta.is_file() {
            out.push((
                canonical_child.display().to_string(),
                canonical_child,
                meta.len(),
            ));
        }
    }
    Ok(())
}

fn read_source_file_no_follow(path: &Path) -> Result<Vec<u8>, OrbitError> {
    let mut options = OpenOptions::new();
    options.read(true);
    apply_no_follow_flags(&mut options);
    let mut file = options
        .open(path)
        .map_err(|err| OrbitError::Io(format!("open source file '{}': {err}", path.display())))?;
    let meta = file
        .metadata()
        .map_err(|err| OrbitError::Io(format!("stat source file '{}': {err}", path.display())))?;
    if !meta.is_file() {
        return Err(OrbitError::InvalidInput(format!(
            "source path '{}' must be a regular file",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|err| OrbitError::Io(format!("read source file '{}': {err}", path.display())))?;
    Ok(bytes)
}

fn scan_verified_sources(
    sources: &[ValidatedSource],
    needed_keys: &BTreeSet<(u64, String)>,
    expected_blob_names: &BTreeMap<String, BTreeSet<(u64, String)>>,
    has_missing_targets: bool,
) -> Result<SourceScanResult, OrbitError> {
    let needed_sizes: BTreeSet<u64> = needed_keys.iter().map(|(size, _)| *size).collect();
    let mut matched: BTreeMap<(u64, String), VerifiedSourceBlob> = BTreeMap::new();
    let mut mismatches = Vec::new();

    for source in sources {
        match source {
            ValidatedSource::File {
                display_path,
                canonical_path,
            } => {
                let bytes = read_source_file_no_follow(canonical_path)?;
                let len = bytes.len() as u64;
                let digest = sha256_hex(&bytes);
                let key = (len, digest.clone());
                if needed_keys.contains(&key) {
                    matched.entry(key).or_insert(VerifiedSourceBlob {
                        display_path: display_path.clone(),
                        bytes,
                    });
                } else if has_missing_targets {
                    mismatches.push(format!(
                        "source file '{display_path}' ({len} bytes, sha256={digest}) does not match any missing artifact blob's expected SHA-256 and byte size"
                    ));
                }
            }
            ValidatedSource::Directory { files } => {
                for (display_path, canonical_path, file_size) in files {
                    let named_targets = canonical_path
                        .file_name()
                        .and_then(|value| value.to_str())
                        .and_then(|name| expected_blob_names.get(name));
                    let size_candidate = needed_sizes.contains(file_size);
                    if !size_candidate && named_targets.is_none() {
                        continue;
                    }
                    let bytes = read_source_file_no_follow(canonical_path)?;
                    let len = bytes.len() as u64;
                    let digest = sha256_hex(&bytes);
                    let key = (len, digest.clone());
                    if needed_keys.contains(&key) {
                        matched.entry(key).or_insert(VerifiedSourceBlob {
                            display_path: display_path.clone(),
                            bytes,
                        });
                    } else if let Some(expected_set) = named_targets {
                        let expected_summary = expected_set
                            .iter()
                            .map(|(size, sha)| format!("{size} bytes, sha256={sha}"))
                            .collect::<Vec<_>>()
                            .join(" or ");
                        mismatches.push(format!(
                            "source file '{display_path}' ({len} bytes, sha256={digest}) does not match expected {expected_summary}"
                        ));
                    }
                }
            }
        }
    }

    Ok(SourceScanResult {
        matched,
        mismatches,
    })
}
