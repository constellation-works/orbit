//! Operator-scoped inspection and repair of missing task artifact payload blobs.
//!
//! Dry-run previews open bundles read-only without creating lock files or
//! modifying state (STD-01 §R31). Confirmed repairs acquire each task's native
//! exclusive bundle lock, validate full entry identity under the lock, use
//! descriptor-relative `O_NOFOLLOW` traversal for source reads and atomic
//! no-replace publication for restored blobs (STD-05 §R6/R7/R21), and journal
//! repair intent in `artifacts/.repair-pending.yaml` so a crash between
//! manifest/blob publication and history emission always settles the
//! `artifact_blobs_repaired` audit event on retry without duplicates.

mod inspection;
pub(super) mod journal;
mod source;

use chrono::Utc;
use orbit_common::security::release::sha256_hex;
use orbit_common::security::token::random_hex;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{
    ArtifactPayloadLoss, TASK_ARTIFACT_SCHEMA_VERSION, TASK_ARTIFACTS_DIR_NAME,
    validate_orb_task_id,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::TaskV2Store;
use crate::contract::{
    ArtifactBlobCondition, ArtifactBlobRepairAction, ArtifactBlobRepairEntry,
    ArtifactBlobRepairReport, ArtifactBlobRepairRequest,
};
use crate::driver::file::task_bundle::artifact_blob::{
    reject_symlink_artifact_blob_components, resolve_contained_artifact_blob,
    write_contained_restored_artifact_blob,
};
use crate::driver::file::task_bundle::{ManifestBlobReadFailure, read_verified_manifest_blob};
use inspection::PlannedTaskEntry;
use journal::{PendingArtifactBlobRepair, PendingRepairEntry, RepairHistoryEvent};
use source::VerifiedSourceBlob;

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
        let reason = validate_repair_request_inputs(request)?;
        let validated_sources = source::open_validated_sources(&request.source_paths)?;
        let targets = self.resolve_repair_targets(&request.task_ids)?;

        let mut pending_journal_tasks = BTreeSet::new();
        for (task_id, bundle_dir) in &targets {
            if journal::has_pending_repair_journal(bundle_dir)? {
                pending_journal_tasks.insert(task_id.clone());
            }
        }
        if request.confirm
            && request.source_paths.is_empty()
            && !request.acknowledge_loss
            && pending_journal_tasks.is_empty()
        {
            return Err(OrbitError::InvalidInput(
                "--confirm requires at least one repair action: pass --source <PATH> to restore \
                 verified blobs, --acknowledge-loss --reason <TEXT> to mark unrecoverable missing \
                 blobs as lost, or both"
                    .to_string(),
            ));
        }

        // Before scanning for new work during `--confirm`, settle any leftover
        // `.repair-pending.yaml` journal from a prior interrupted repair so no
        // committed manifest/blob change ever loses its audit history event.
        if request.confirm {
            for task_id in &pending_journal_tasks {
                self.with_task_lock(task_id, || Ok(()))?;
            }
        }

        let mut scanned_entries = 0usize;
        let mut findings_by_task: BTreeMap<String, Vec<PlannedTaskEntry>> = BTreeMap::new();
        for (task_id, bundle_dir) in &targets {
            let Some(manifest) = inspection::read_artifact_manifest_for_inspection(bundle_dir)?
            else {
                continue;
            };
            let mut files = manifest.files;
            files.sort_by(|left, right| left.path.cmp(&right.path));
            let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
            for file in files {
                scanned_entries += 1;
                if let Some((condition, detail)) =
                    inspection::inspect_blob_condition(&artifacts_root, &file)?
                {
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

        let source_scan = source::scan_verified_sources(
            validated_sources,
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
                        .filter(|entry| inspection::is_corrupt_or_containment(entry.condition))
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
            return Ok(inspection::build_dry_run_report(
                targets.len(),
                scanned_entries,
                &findings_by_task,
                source_scan,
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
            source_mismatches: Vec::new(),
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
        #[cfg(test)]
        fault_hook::run_before_task_lock(task_id);

        self.with_task_lock(task_id, || {
            let mut bundle = self.bundle_store.read_bundle_lightweight(task_id)?;
            let bundle_dir = self.bundle_store.bundle_path(task_id)?;
            let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
            let mut manifest = bundle.artifact_manifest.take().ok_or_else(|| {
                OrbitError::Store(format!(
                    "task '{task_id}' artifact manifest disappeared before repair"
                ))
            })?;

            // Bind full entry identity (path + blob + sha256 + size + condition)
            // under the exclusive lock so concurrent manifest updates can never
            // cause a stale scan to overwrite or mis-acknowledge a changed entry.
            let planned_by_path: BTreeMap<&str, &PlannedTaskEntry> = planned
                .iter()
                .map(|entry| (entry.file.path.as_str(), entry))
                .collect();

            let now = Utc::now();
            let mut planned_restore_entries = Vec::new();
            let mut planned_ack_entries = Vec::new();
            let mut planned_restore_paths = Vec::new();
            let mut planned_ack_paths = Vec::new();

            for (path, expected) in &planned_by_path {
                let Some(live_file) = manifest.files.iter().find(|file| file.path == *path) else {
                    return Err(OrbitError::Store(format!(
                        "task '{task_id}' artifact '{path}' changed concurrently (removed \
                         from manifest since scan); re-run `orbit doctor artifact-blobs`"
                    )));
                };
                if live_file.blob != expected.file.blob
                    || live_file.sha256 != expected.file.sha256
                    || live_file.size_bytes != expected.file.size_bytes
                {
                    return Err(OrbitError::Store(format!(
                        "task '{task_id}' artifact '{path}' changed concurrently (digest, \
                         size, or blob path differs from scan); re-run `orbit doctor \
                         artifact-blobs` to inspect current state"
                    )));
                }
                let Some((live_condition, live_detail)) =
                    inspection::inspect_blob_condition(&artifacts_root, live_file)?
                else {
                    return Err(OrbitError::Store(format!(
                        "task '{task_id}' artifact '{path}' changed concurrently (blob is no \
                         longer missing); re-run `orbit doctor artifact-blobs`"
                    )));
                };
                if inspection::is_corrupt_or_containment(live_condition) {
                    return Err(OrbitError::InvalidInput(format!(
                        "refusing to repair damaged or uncontained artifact blob \
                         '{task_id}:{path}': {}",
                        live_detail.as_deref().unwrap_or(live_condition.as_str())
                    )));
                }
                if live_condition != expected.condition {
                    return Err(OrbitError::Store(format!(
                        "task '{task_id}' artifact '{path}' changed concurrently (condition \
                         changed from {} to {}); re-run `orbit doctor artifact-blobs`",
                        expected.condition.as_str(),
                        live_condition.as_str()
                    )));
                }
                let key = (live_file.size_bytes, live_file.sha256.clone());
                if matched_sources.contains_key(&key) {
                    planned_restore_paths.push(live_file.path.clone());
                    planned_restore_entries.push(PendingRepairEntry {
                        path: live_file.path.clone(),
                        blob: live_file.blob.clone(),
                        sha256: live_file.sha256.clone(),
                        size_bytes: live_file.size_bytes,
                        expected_payload_loss: live_file.payload_loss.clone(),
                    });
                } else if request.acknowledge_loss
                    && live_condition == ArtifactBlobCondition::Missing
                {
                    planned_ack_paths.push(live_file.path.clone());
                    planned_ack_entries.push(PendingRepairEntry {
                        path: live_file.path.clone(),
                        blob: live_file.blob.clone(),
                        sha256: live_file.sha256.clone(),
                        size_bytes: live_file.size_bytes,
                        expected_payload_loss: None,
                    });
                }
            }

            let operation_id = format!("artifact-blob-repair-{}", random_hex(16)?);
            let event_note = journal::build_repair_event_note(
                &planned_restore_paths,
                &planned_ack_paths,
                reason,
            );

            // Write durable repair intent journal BEFORE touching any blob or
            // manifest, anchored on the verified bundle dirfd with no-replace
            // publication, so any crash settles the audit history event cleanly.
            let journal = if !planned_restore_entries.is_empty() || !planned_ack_entries.is_empty()
            {
                let journal = PendingArtifactBlobRepair {
                    schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                    operation_id: operation_id.clone(),
                    publication_receipts: true,
                    at: now,
                    by: request.actor.clone(),
                    write_provenance: request.write_provenance.clone(),
                    restored_entries: planned_restore_entries,
                    acknowledged_entries: planned_ack_entries,
                    reason: reason.map(ToOwned::to_owned),
                    note: event_note.clone(),
                };
                journal::write_pending_repair_journal(&bundle_dir, &journal)?;
                Some(journal)
            } else {
                None
            };

            let mut restored_paths = Vec::new();
            let mut acknowledged_paths = Vec::new();
            let mut entries_out = Vec::new();
            let mut manifest_changed = false;

            let mut manifest_write = self.bundle_store.begin_manifest_write(task_id)?;

            for file in &mut manifest.files {
                let Some(expected) = planned_by_path.get(file.path.as_str()) else {
                    continue;
                };
                let key = (file.size_bytes, file.sha256.clone());
                if let Some(source_blob) = matched_sources.get(&key) {
                    if source_blob.bytes.len() as u64 != file.size_bytes
                        || sha256_hex(&source_blob.bytes) != file.sha256
                    {
                        return Err(OrbitError::InvalidInput(format!(
                            "verified source bytes no longer match expected SHA-256 and size \
                             for '{task_id}:{}'",
                            file.path
                        )));
                    }
                    write_contained_restored_artifact_blob(
                        &artifacts_root,
                        &file.blob,
                        &source_blob.bytes,
                        &journal::receipt_name(&operation_id, &file.path),
                    )?;
                    read_verified_manifest_blob(&artifacts_root, file).map_err(|failure| {
                        match failure {
                            ManifestBlobReadFailure::Payload(fault) => OrbitError::Store(format!(
                                "restored blob verification failed for '{task_id}:{}': \
                                 {fault:?}",
                                file.path
                            )),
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
                        condition: expected.condition,
                        local_match: true,
                        matched_source: Some(source_blob.display_path.clone()),
                        action: ArtifactBlobRepairAction::Restored,
                        payload_loss: None,
                        detail: None,
                    });
                } else if request.acknowledge_loss
                    && expected.condition == ArtifactBlobCondition::Missing
                {
                    reject_symlink_artifact_blob_components(&artifacts_root, &file.blob)?;
                    if resolve_contained_artifact_blob(&artifacts_root, &file.blob)?.is_some() {
                        return Err(OrbitError::Store(format!(
                            "artifact blob '{task_id}:{}' reappeared before loss \
                             acknowledgment",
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
                        condition: expected.condition,
                        local_match: false,
                        matched_source: None,
                        action: ArtifactBlobRepairAction::AcknowledgedLoss,
                        payload_loss: Some(loss),
                        detail: None,
                    });
                } else {
                    let action = match expected.condition {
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
                        condition: expected.condition,
                        local_match: false,
                        matched_source: None,
                        action,
                        payload_loss: file.payload_loss.clone(),
                        detail: expected.detail.clone(),
                    });
                }
            }

            if manifest_changed {
                manifest_write.publish_manifest(&manifest)?;
            }
            manifest_write.finish()?;
            drop(manifest_write);

            #[cfg(test)]
            if let Some(error) = fault_hook::take_after_manifest_fault(task_id) {
                return Err(error);
            }

            if !restored_paths.is_empty() || !acknowledged_paths.is_empty() {
                self.append_repair_history_event(
                    task_id,
                    &mut bundle,
                    RepairHistoryEvent {
                        operation_id: &operation_id,
                        at: now,
                        actor: &request.actor,
                        note: event_note,
                        write_provenance: request.write_provenance.as_ref(),
                    },
                )?;
                #[cfg(test)]
                if let Some(error) = fault_hook::take_after_event_fault() {
                    return Err(error);
                }
                if let Some(journal) = &journal {
                    journal::cleanup_repair_receipts(&artifacts_root, journal)?;
                }
                journal::remove_pending_repair_journal(&bundle_dir)?;
            }

            entries_out.sort_by(|left, right| left.artifact_path.cmp(&right.artifact_path));
            Ok(entries_out)
        })
    }
}

fn validate_repair_request_inputs(
    request: &ArtifactBlobRepairRequest,
) -> Result<Option<String>, OrbitError> {
    if request.actor.trim().is_empty() {
        return Err(OrbitError::InvalidInput(
            "repair actor must not be empty".to_string(),
        ));
    }
    for task_id in &request.task_ids {
        validate_orb_task_id(task_id)?;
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
    Ok(trimmed_reason)
}

#[cfg(test)]
pub(crate) mod fault_hook;
