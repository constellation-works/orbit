use chrono::DateTime;
use std::collections::BTreeSet;

use super::*;
use crate::claim::{coverage_witness, reject_reserved_artifact, review_report_history};
use crate::driver::file::task_bundle::acknowledged_loss_error;
use crate::driver::file::task_bundle::artifact_blob;
use crate::driver::file::task_bundle::artifact_blob::BlobReadError;
use crate::repository::task_bundle::StatusWrite;

/// One initial artifact blob staged into a new task bundle: its blob path
/// and its bytes.
pub(super) type InitialArtifactBlob = (String, Vec<u8>);

impl TaskV2Store {
    pub(crate) fn get_task_artifacts(
        &self,
        id: &str,
    ) -> Result<Option<Vec<TaskArtifact>>, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        self.ensure_recovered()?;
        let bundle = match self.bundle_store.read_bundle(id) {
            Ok(bundle) => bundle,
            Err(OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            }) => return Ok(None),
            Err(err) => return Err(err),
        };
        let Some(manifest) = bundle.artifact_manifest else {
            return Ok(Some(Vec::new()));
        };
        let bundle_dir = self.bundle_store.bundle_path(id)?;
        let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
        let mut artifacts = Vec::new();
        for file in manifest.files {
            // Absence is an error. Skipping the entry would change the result
            // count and the stable path order callers observe.
            let Some(content) =
                artifact_blob::read_contained_artifact_blob(&artifacts_root, &file.blob)?
            else {
                if let Some(loss) = &file.payload_loss {
                    return Err(acknowledged_loss_error(id, &file, loss));
                }
                return Err(OrbitError::Io(format!(
                    "artifact blob '{}' is missing",
                    artifacts_root.join(&file.blob).display()
                )));
            };
            artifacts.push(TaskArtifact {
                path: file.path,
                media_type: file.media_type,
                content,
                created_by: Some(file.created_by),
            });
        }
        artifacts.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(Some(artifacts))
    }

    pub(crate) fn get_task_artifact_manifest(
        &self,
        id: &str,
    ) -> Result<Option<Vec<ArtifactManifestFileV2>>, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        self.ensure_recovered()?;
        // Only the manifest is returned, so read it alone: assembling the
        // whole bundle would parse the envelope, bodies, events and comments
        // on every call, which grows with the task's history.
        let manifest = match self.bundle_store.read_artifact_manifest(id) {
            Ok(manifest) => manifest,
            Err(OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            }) => return Ok(None),
            Err(err) => return Err(err),
        };
        let Some(manifest) = manifest else {
            return Ok(Some(Vec::new()));
        };
        let mut files = manifest.files;
        files.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(Some(files))
    }

    pub(crate) fn get_task_artifact(
        &self,
        id: &str,
        path: &str,
    ) -> Result<Option<TaskArtifact>, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        self.ensure_recovered()?;
        self.observe_task_artifact(id, path)
    }

    /// Read the requested artifact without recovering the partition or
    /// requiring unrelated payloads to be readable.
    pub(crate) fn observe_task_artifact(
        &self,
        id: &str,
        path: &str,
    ) -> Result<Option<TaskArtifact>, OrbitError> {
        let path = normalize_v2_artifact_path(path)?;
        let manifest = match self.bundle_store.read_artifact_manifest(id) {
            Ok(manifest) => manifest,
            Err(OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            }) => return Ok(None),
            Err(err) => return Err(err),
        };
        let Some(manifest) = manifest else {
            return Ok(None);
        };
        let Some(file) = manifest.files.into_iter().find(|file| file.path == path) else {
            return Ok(None);
        };
        let content = self.bundle_store.read_manifest_blob(id, &file)?;
        Ok(Some(TaskArtifact {
            path: file.path,
            media_type: file.media_type,
            content,
            created_by: Some(file.created_by),
        }))
    }

    /// Read the blob `file` already describes, without a bundle read.
    ///
    /// Admission holds a listed row's manifest and only needs the one pilot
    /// receipt. Hashing every artifact in the bundle would repeat that work
    /// for each backlog task.
    pub(crate) fn read_manifest_artifact(
        &self,
        id: &str,
        file: &ArtifactManifestFileV2,
    ) -> Result<TaskArtifact, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        file.validate()
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        self.ensure_recovered()?;
        let content = self.bundle_store.read_manifest_blob(id, file)?;
        Ok(TaskArtifact {
            path: file.path.clone(),
            media_type: file.media_type.clone(),
            content,
            created_by: Some(file.created_by.clone()),
        })
    }

    /// Authenticate one manifest entry without returning its bytes, allowing
    /// operator-acknowledged lost entries whose blob is absent while still
    /// refusing containment violations, tampered blobs, and unacknowledged loss.
    pub(crate) fn verify_manifest_artifact(
        &self,
        id: &str,
        file: &ArtifactManifestFileV2,
    ) -> Result<(), OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        file.validate()
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        self.ensure_recovered()?;
        self.bundle_store.verify_manifest_blob(id, file)
    }

    pub(crate) fn upsert_task_artifacts(
        &self,
        id: &str,
        fields: &TaskArtifactUpdateParams,
    ) -> Result<(), OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        if fields.upsert_artifacts.is_empty() {
            return Ok(());
        }
        if fields.actor.trim().is_empty() {
            return Err(OrbitError::InvalidInput(
                "task actor must not be empty".to_string(),
            ));
        }

        let mut artifacts = normalize_and_validate_artifacts(&fields.upsert_artifacts)?;
        if let Some(artifact) = artifacts
            .iter()
            .find(|a| a.path == orbit_types::workflow::automation::COVERAGE_ARTIFACT)
            && let Some(run_id) = &fields.owner_run_id
        {
            artifacts.push(coverage_witness(id, &artifact.content, run_id, None)?);
        }
        self.with_task_lock(id, || {
            let mut bundle = self.read_existing_bundle(id)?;
            let bundle_dir = self.bundle_store.bundle_path(id)?;
            let files_dir = bundle_dir
                .join(TASK_ARTIFACTS_DIR_NAME)
                .join(TASK_ARTIFACT_FILES_DIR_NAME);
            orbit_common::fs::io::create_private_dir_all(&files_dir)
                .map_err(|err| OrbitError::Io(err.to_string()))?;

            let mut by_path = bundle
                .artifact_manifest
                .take()
                .unwrap_or(ArtifactManifestV2 {
                    schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                    files: Vec::new(),
                })
                .files
                .into_iter()
                .map(|file| (file.path.clone(), file))
                .collect::<BTreeMap<_, _>>();

            let now = Utc::now();
            let mut artifacts = artifacts.clone();
            if let Some(history) =
                review_report_history(&bundle_dir, &by_path, &artifacts, &fields.actor, now, true)?
            {
                artifacts.push(history);
            }
            // The manifest is its own recorded write: its publish commits the
            // artifacts, whatever becomes of the envelope write that follows.
            let mut manifest_write = self.bundle_store.begin_manifest_write(id)?;
            let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
            for artifact in &artifacts {
                let path = normalize_v2_artifact_path(&artifact.path)?;
                let sha256 = sha256_hex(&artifact.content);
                let blob = immutable_artifact_blob(&path, &sha256);
                let destination = artifacts_root.join(&blob);
                let write_blob = || {
                    atomic_write_bytes(&destination, &artifact.content)
                        .map_err(|err| OrbitError::from_write_io(&destination, err))
                };
                match artifact_blob::read_contained_artifact_blob(&artifacts_root, &blob) {
                    Ok(Some(existing)) if existing == artifact.content => {}
                    Ok(Some(_)) => {
                        return Err(OrbitError::Store(format!(
                            "artifact blob {} has unexpected content",
                            destination.display()
                        )));
                    }
                    // A missing blob is written. An escaping symlink is not a
                    // stored blob: replace the directory entry rather than
                    // comparing the outside target. `atomic_write_bytes`
                    // renames over that entry and does not follow it.
                    Ok(None) => write_blob()?,
                    Err(BlobReadError::OutsideRoot(_)) => {
                        write_blob()?;
                    }
                    Err(err) => return Err(err.into()),
                }
                by_path.insert(
                    path.clone(),
                    ArtifactManifestFileV2 {
                        actor: fields
                            .write_provenance
                            .as_ref()
                            .and_then(|write| write.actor.clone()),
                        origin: fields.origin.clone(),
                        writer: fields.writer,
                        path: path.clone(),
                        blob,
                        sha256,
                        media_type: artifact.media_type.clone(),
                        size_bytes: artifact.content.len() as u64,
                        created_by: fields.actor.clone(),
                        created_at: now,
                        payload_loss: None,
                    },
                );
            }

            let manifest = ArtifactManifestV2 {
                schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                files: by_path.into_values().collect(),
            };
            manifest_write.publish_manifest(&manifest)?;
            manifest_write.finish()?;
            drop(manifest_write);

            let mut pending = self
                .bundle_store
                .begin_pending_write(id, StatusWrite::Kept)?;
            let context_files = bundle.envelope.context_files.clone();
            let mut pending_events: Vec<TaskEventRowV2> = Vec::new();
            let creation_sealed_at = append_creation_grant(
                &mut bundle,
                &context_files,
                &[],
                &fields.actor,
                now,
                &mut pending_events,
            )?;
            stamp_pending_events(
                &mut bundle.events,
                &mut pending_events,
                fields.write_provenance.as_ref(),
            );
            self.bundle_store.append_events(id, &pending_events)?;
            bundle.envelope.updated_at = now;
            bundle.envelope.context_creation_sealed_at = creation_sealed_at;
            self.bundle_store
                .publish_pending_envelope(&mut pending, id, &bundle.envelope)?;
            pending.finish()?;
            drop(pending);
            self.publish_task_index(&bundle.envelope, "task artifact update")?;
            Ok(())
        })
    }
}

fn normalize_and_validate_artifacts(raw: &[TaskArtifact]) -> Result<Vec<TaskArtifact>, OrbitError> {
    use orbit_types::workflow::automation::{COVERAGE_ARTIFACT, CoverageEvidence};
    let mut artifacts = raw.to_vec();
    for artifact in &mut artifacts {
        artifact.path = normalize_v2_artifact_path(&artifact.path)?;
        reject_reserved_artifact(&artifact.path, false)?;
        // Settlement reads these bytes only after the action stops, when
        // nobody can fix them; refusing here hands the submitter the
        // exact error while its run can still re-put the file.
        if artifact.path == COVERAGE_ARTIFACT {
            let invalid_coverage = |error| {
                OrbitError::InvalidInput(format!(
                    "{COVERAGE_ARTIFACT} is not valid coverage evidence: {error}; \
                     correct the named field using the assigned task's evidence template \
                     (preserve its version and frozen identity), then re-put the corrected file"
                ))
            };
            let mut decoder = serde_json::Deserializer::from_slice(&artifact.content);
            serde_path_to_error::deserialize::<_, CoverageEvidence>(&mut decoder)
                .map_err(|error| invalid_coverage(error.to_string()))?;
            // Like from_slice, reject anything after the one JSON value.
            decoder
                .end()
                .map_err(|error| invalid_coverage(error.to_string()))?;
        }
    }
    Ok(artifacts)
}

/// Validate and build manifest entries plus `(blob_path, bytes)` pairs for
/// initial artifacts published in the same bundle commit as task creation.
pub(super) fn prepare_initial_artifacts(
    raw: &[TaskArtifact],
    actor: &str,
    write_provenance: Option<&orbit_types::task::TaskWriteProvenance>,
    now: DateTime<Utc>,
) -> Result<(Option<ArtifactManifestV2>, Vec<InitialArtifactBlob>), OrbitError> {
    if raw.is_empty() {
        return Ok((None, Vec::new()));
    }
    let artifacts = normalize_and_validate_artifacts(raw)?;
    let mut seen = BTreeSet::new();
    let mut files = Vec::with_capacity(artifacts.len());
    let mut blobs = Vec::with_capacity(artifacts.len());
    for artifact in artifacts {
        if !seen.insert(artifact.path.clone()) {
            return Err(OrbitError::InvalidInput(format!(
                "duplicate initial artifact path '{}'",
                artifact.path
            )));
        }
        if artifact.media_type.trim().is_empty() {
            return Err(OrbitError::InvalidInput(
                "artifact media type must not be empty".to_string(),
            ));
        }
        let sha256 = sha256_hex(&artifact.content);
        let blob = immutable_artifact_blob(&artifact.path, &sha256);
        let created_by = artifact
            .created_by
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| actor.to_string());
        files.push(ArtifactManifestFileV2 {
            actor: write_provenance.and_then(|write| write.actor.clone()),
            origin: None,
            writer: None,
            path: artifact.path,
            blob: blob.clone(),
            sha256,
            media_type: artifact.media_type,
            size_bytes: artifact.content.len() as u64,
            created_by,
            created_at: now,
            payload_loss: None,
        });
        blobs.push((blob, artifact.content));
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    Ok((
        Some(ArtifactManifestV2 {
            schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
            files,
        }),
        blobs,
    ))
}

/// Builds the durable blob path from an artifact path and its content digest.
///
/// Hashing both values keeps identical contents at different artifact paths
/// in separate blobs.
fn immutable_artifact_blob(path: &str, sha256: &str) -> String {
    format!(
        "{TASK_ARTIFACT_FILES_DIR_NAME}/.blob-{}-{sha256}",
        sha256_hex(path.as_bytes())
    )
}
