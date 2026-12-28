//! Fail-closed, same-authority recovery from a validated task publication.
//! Publish staged bundles, bindings and index rows with restore rollback.

use orbit_common::OrbitError;
use orbit_common::fs::io::create_private_dir_all;
use orbit_types::task::TaskEnvelopeV2;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use super::inspect::{ValidatedPublicationBundle, load_validated_publication};
use super::publication::assert_registered_workspace_pairing;
use super::{
    OmittedAttachment, PublicationInspectRequest, local_task_number, log_rollback_failure,
    rebuild_workspace_task_indexes_from_disk,
};
use crate::driver::file::task_bundle::{
    read_bundle_at, write_bundle_at, write_bundle_with_artifacts_at,
};
use crate::repository::task_index::TaskRegistryStore;

const RESTORE_LABEL: &str = "publication restore";

/// Destination policy for same-authority recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicationRestoreMode {
    /// Refuse any destination that already contains a canonical task.
    EmptyDestination,
    /// Permit existing ids only when their full canonical bundle content is
    /// identical to the publication. Missing ids are restored normally.
    AllowIdenticalRetry,
}

/// Whether the publication contained every task attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicationRecoveryCompleteness {
    Complete,
    IncompleteAttachments,
}

/// Pairing inputs and the explicitly selected destination policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicationRestoreRequest {
    /// Existing task-registry partition that receives restored bundles.
    pub task_workspace_id: String,
    pub publication: PublicationInspectRequest,
    pub mode: PublicationRestoreMode,
}

/// Result of a committed restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicationRestoreOutcome {
    pub workspace_id: String,
    pub publication_id: String,
    pub generation: u64,
    pub restored_task_ids: Vec<String>,
    pub already_present_task_ids: Vec<String>,
    pub omitted_attachments: Vec<OmittedAttachment>,
    pub completeness: PublicationRecoveryCompleteness,
}

struct RestoreGuard<'a> {
    registry: &'a TaskRegistryStore,
    workspace_id: String,
    previous_envelopes: Vec<orbit_types::task::TaskEnvelopeV2>,
    previous_allocator: u32,
    advanced_allocator: Option<u32>,
    published_dirs: Vec<PathBuf>,
    registered_ids: Vec<String>,
    armed: bool,
}

impl<'a> RestoreGuard<'a> {
    fn new(
        registry: &'a TaskRegistryStore,
        workspace_id: String,
        previous_envelopes: Vec<orbit_types::task::TaskEnvelopeV2>,
        previous_allocator: u32,
    ) -> Self {
        Self {
            registry,
            workspace_id,
            previous_envelopes,
            previous_allocator,
            advanced_allocator: None,
            published_dirs: Vec::new(),
            registered_ids: Vec::new(),
            armed: true,
        }
    }

    fn commit(&mut self) {
        self.armed = false;
    }

    fn rollback(&mut self) {
        for task_id in self.registered_ids.iter().rev() {
            log_rollback_failure(
                "unregister restored task",
                self.registry
                    .unregister_task_bundle(task_id, &self.workspace_id),
            );
        }
        log_rollback_failure(
            "restore workspace task indexes",
            self.registry
                .replace_workspace_task_indexes(&self.workspace_id, &self.previous_envelopes),
        );
        for dir in self.published_dirs.iter().rev() {
            log_rollback_failure("remove restored bundle", fs::remove_dir_all(dir));
        }
        if let Some(current) = self.advanced_allocator {
            log_rollback_failure(
                "restore task id allocator",
                self.registry
                    .restore_allocator_after_failed_restore(current, self.previous_allocator),
            );
        }
        self.armed = false;
    }
}

impl Drop for RestoreGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.rollback();
        }
    }
}

/// Restore a task publication without renumbering, implicit identity adoption,
/// or partial canonical mutation.
pub fn restore_publication(
    env: &orbit_common::Env,
    registry: &TaskRegistryStore,
    request: PublicationRestoreRequest,
) -> Result<PublicationRestoreOutcome, OrbitError> {
    // The inspector owns repository fetch, branch/commit lineage, envelope
    // pairing, schema support, bundle validation, JSONL validation, omission
    // validation, and attachment checksum verification. Recovery consumes that
    // exact result rather than recreating a second validation path. The
    // snapshot owns the private checkout its `source_dir`s point into, so it
    // stays alive until staging below has copied every artifact from it.
    let validated = load_validated_publication(env, request.publication.clone())?;
    let envelope = &validated.inspection.envelope;
    let task_workspace_id = request.task_workspace_id.clone();
    assert_registered_workspace_pairing(
        RESTORE_LABEL,
        registry,
        &task_workspace_id,
        &request.publication.source_repository_fingerprint,
    )?;

    let existing = registry.tasks_for_workspace(&task_workspace_id)?;
    let destination_has_entries = canonical_destination_has_entries(
        registry.workspaces_dir().join(&task_workspace_id).as_path(),
    )?;
    if request.mode == PublicationRestoreMode::EmptyDestination
        && (!existing.is_empty() || destination_has_entries)
    {
        return Err(restore_error(format!(
            "task workspace '{task_workspace_id}' is not an empty restore destination"
        )));
    }

    let previous_envelopes = existing
        .iter()
        .map(|binding| read_bundle_at(&binding.canonical_path).map(|bundle| bundle.envelope))
        .collect::<Result<Vec<_>, _>>()?;

    let mut missing = Vec::new();
    let mut already_present = Vec::new();
    for published in &validated.bundles {
        let task_id = &published.bundle.envelope.id;
        match registry.find_task_binding(task_id)? {
            None => {
                let destination =
                    registry.canonical_task_bundle_path(&task_workspace_id, task_id)?;
                if destination.exists() {
                    return Err(restore_error(format!(
                        "canonical path for task '{task_id}' exists without a registry binding"
                    )));
                }
                missing.push(published);
            }
            Some(binding) => {
                let identical = binding.partition_id == task_workspace_id
                    && read_bundle_at(&binding.canonical_path)
                        .is_ok_and(|bundle| bundle == published.bundle);
                if request.mode != PublicationRestoreMode::AllowIdenticalRetry || !identical {
                    return Err(restore_error(format!(
                        "task id '{task_id}' collides with non-identical canonical content"
                    )));
                }
                already_present.push(task_id.clone());
            }
        }
    }

    if missing.is_empty() {
        return Ok(outcome(envelope, Vec::new(), already_present));
    }

    preflight_restored_relations(registry, &task_workspace_id, &missing)?;

    let workspace_root = registry.workspaces_dir().join(&task_workspace_id);
    create_private_dir_all(&workspace_root)
        .map_err(|error| OrbitError::from_write_io(&workspace_root, error))?;
    let staging = super::private_tempdir::create_private_tempdir_in(
        &workspace_root,
        ".orbit-publication-restore-",
    )?;
    for published in &missing {
        stage_bundle(staging.path(), published)?;
    }

    let restored_ids = missing
        .iter()
        .map(|published| published.bundle.envelope.id.clone())
        .collect::<Vec<_>>();
    commit_restore(
        registry,
        &task_workspace_id,
        staging.path(),
        &restored_ids,
        previous_envelopes,
    )?;
    Ok(outcome(envelope, restored_ids, already_present))
}

/// Refuse a bundle whose relation names a task that neither the registry nor
/// this restore holds. The index rebuild accepts such a relation, so this is the
/// only check, and it runs before the restore writes, moves or registers
/// anything. Tasks already in the destination are not checked: a missing target
/// they have is not the restore's to refuse.
fn preflight_restored_relations(
    registry: &TaskRegistryStore,
    workspace_id: &str,
    missing: &[&ValidatedPublicationBundle],
) -> Result<(), OrbitError> {
    let envelopes = missing
        .iter()
        .map(|published| published.bundle.envelope.clone())
        .collect::<Vec<_>>();
    let restored_ids = envelopes
        .iter()
        .map(|envelope| envelope.id.clone())
        .collect::<BTreeSet<_>>();
    registry.reject_unresolved_landing_relations(workspace_id, &envelopes, &restored_ids)
}

fn canonical_destination_has_entries(workspace_root: &Path) -> Result<bool, OrbitError> {
    let entries = match fs::read_dir(workspace_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(OrbitError::from_write_io(workspace_root, error)),
    };
    for entry in entries {
        let entry = entry.map_err(|error| OrbitError::from_write_io(workspace_root, error))?;
        if partition_infrastructure_name(&entry.file_name()) {
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

/// Coordinated composition writes markers, lock files and commit leases into
/// an otherwise empty partition (`.task-commit-required`,
/// `.task-commit-pending`, `.task-commit.lock`, `.task-commit-applying/`). Restore staging uses a `.orbit-publication-restore-`
/// prefix. EmptyDestination means "no leftover canonical task content", not
/// "the directory is byte-empty".
fn partition_infrastructure_name(name: &OsStr) -> bool {
    name.to_str().is_some_and(|value| value.starts_with('.'))
}

fn stage_bundle(root: &Path, published: &ValidatedPublicationBundle) -> Result<(), OrbitError> {
    let target = root.join(&published.bundle.envelope.id);
    if published
        .bundle
        .artifact_manifest
        .as_ref()
        .is_some_and(|manifest| !manifest.files.is_empty())
    {
        write_bundle_with_artifacts_at(&target, &published.bundle, &published.source_dir)
    } else {
        write_bundle_at(&target, &published.bundle)
    }
}

fn outcome(
    envelope: &super::PublicationEnvelope,
    restored_task_ids: Vec<String>,
    already_present_task_ids: Vec<String>,
) -> PublicationRestoreOutcome {
    let completeness = if envelope.omitted_attachments.is_empty() {
        PublicationRecoveryCompleteness::Complete
    } else {
        PublicationRecoveryCompleteness::IncompleteAttachments
    };
    PublicationRestoreOutcome {
        workspace_id: envelope.workspace_id.clone(),
        publication_id: envelope.publication_id.clone(),
        generation: envelope.generation,
        restored_task_ids,
        already_present_task_ids,
        omitted_attachments: envelope.omitted_attachments.clone(),
        completeness,
    }
}

fn restore_error(message: impl Into<String>) -> OrbitError {
    OrbitError::InvalidInput(format!("{RESTORE_LABEL}: {}", message.into()))
}

pub(crate) fn commit_restore(
    registry: &TaskRegistryStore,
    workspace_id: &str,
    staging: &Path,
    restored_ids: &[String],
    previous_envelopes: Vec<TaskEnvelopeV2>,
) -> Result<(), OrbitError> {
    let previous_allocator = registry.allocator_next_number()?;
    let mut guard = RestoreGuard::new(
        registry,
        workspace_id.to_owned(),
        previous_envelopes,
        previous_allocator,
    );

    for task_id in restored_ids {
        let source = staging.join(task_id);
        let destination = registry.canonical_task_bundle_path(workspace_id, task_id)?;
        fs::rename(&source, &destination)
            .map_err(|error| OrbitError::from_write_io(&destination, error))?;
        guard.published_dirs.push(destination);
    }

    // The bundles are already in place, so the whole restored set is bound in a
    // single commit rather than one WAL fsync per task.
    let bindings = restored_ids
        .iter()
        .map(|task_id| {
            registry
                .canonical_task_bundle_path(workspace_id, task_id)
                .map(|path| (task_id.clone(), path))
        })
        .collect::<Result<Vec<_>, _>>()?;
    registry.register_task_bundles(workspace_id, &bindings)?;
    guard.registered_ids.extend(restored_ids.iter().cloned());

    rebuild_workspace_task_indexes_from_disk(registry, workspace_id)?;

    let local_prefix = registry.local_task_prefix()?;
    let target_allocator = restored_ids
        .iter()
        .filter_map(|task_id| local_task_number(task_id, &local_prefix))
        .max()
        .map_or(Ok(previous_allocator), |value| {
            value.checked_add(1).ok_or_else(|| {
                OrbitError::InvalidInput(
                    "publication restore: local task id exceeds maximum allocatable task id".into(),
                )
            })
        })?
        .max(previous_allocator);
    if target_allocator > previous_allocator {
        registry.bump_allocator_to_at_least(target_allocator)?;
        guard.advanced_allocator = Some(target_allocator);
    }

    guard.commit();
    Ok(())
}
